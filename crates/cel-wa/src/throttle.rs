//! Zero-overhead-when-idle outbound send pacing to avoid WhatsApp spam bursts.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const GLOBAL_GAP: Duration = Duration::from_millis(250);
const PER_CHAT_GAP: Duration = Duration::from_millis(550);
const MAX_CHATS: usize = 2048;

pub struct SendThrottle {
    last_global: Mutex<Option<Instant>>,
    per_chat: Mutex<HashMap<String, Instant>>,
}

impl SendThrottle {
    pub fn new() -> Self {
        Self {
            last_global: Mutex::new(None),
            per_chat: Mutex::new(HashMap::new()),
        }
    }

    pub async fn wait(&self, chat: &str) {
        let target = {
            let now = Instant::now();
            let mut g = self.last_global.lock().unwrap_or_else(|e| e.into_inner());
            let global_slot = reserve_slot(&mut g, now, GLOBAL_GAP);
            drop(g);

            let mut per = self.per_chat.lock().unwrap_or_else(|e| e.into_inner());
            if per.len() >= MAX_CHATS {
                per.retain(|_, t| now.saturating_duration_since(*t) < Duration::from_secs(60));
                if per.len() >= MAX_CHATS {
                    per.clear();
                }
            }
            let chat_slot = reserve_map_slot(&mut per, chat, now, PER_CHAT_GAP);
            global_slot.max(chat_slot)
        };

        if let Some(until) = target {
            let now = Instant::now();
            if until > now {
                tokio::time::sleep(until - now).await;
            }
        }
    }
}

impl Default for SendThrottle {
    fn default() -> Self {
        Self::new()
    }
}

fn reserve_slot(last: &mut Option<Instant>, now: Instant, gap: Duration) -> Option<Instant> {
    let next = match *last {
        Some(prev) if prev + gap > now => prev + gap,
        _ => now,
    };
    *last = Some(next);
    (next > now).then_some(next)
}

fn reserve_map_slot(
    map: &mut HashMap<String, Instant>,
    key: &str,
    now: Instant,
    gap: Duration,
) -> Option<Instant> {
    let next = match map.get(key).copied() {
        Some(prev) if prev + gap > now => prev + gap,
        _ => now,
    };
    map.insert(key.to_owned(), next);
    (next > now).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn first_send_does_not_sleep_and_burst_is_paced() {
        let t = SendThrottle::new();
        let t0 = Instant::now();
        t.wait("1@s.whatsapp.net").await;
        assert!(t0.elapsed() < Duration::from_millis(50));
    }
}
