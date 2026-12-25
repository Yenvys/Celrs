//! Guards outbound sends during WhatsApp temporary bans (402) and reach-out timelocks (463).

use cel_plugin_api::{BotError, BotResult};
use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MAX_SEEN_CHATS: usize = 8_192;

#[derive(Default)]
struct Inner {
    banned_until: Option<Instant>,
    restricted: bool,
    seen: HashSet<String>,
    seen_order: VecDeque<String>,
}

#[derive(Default)]
pub struct BanState {
    inner: Mutex<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl BanState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_temporary_ban(&self, expire: Duration, now: Instant) {
        lock(&self.inner).banned_until = Some(now + expire);
    }

    pub fn on_reachout(&self, active: Option<bool>) {
        if let Some(flag) = active {
            lock(&self.inner).restricted = flag;
        }
    }

    pub fn note_inbound(&self, chat: &str) {
        let mut inner = lock(&self.inner);
        if inner.seen.contains(chat) {
            return;
        }
        while inner.seen.len() >= MAX_SEEN_CHATS {
            if let Some(oldest) = inner.seen_order.pop_front() {
                inner.seen.remove(&oldest);
            } else {
                inner.seen.clear();
                break;
            }
        }
        let owned = chat.to_owned();
        inner.seen_order.push_back(owned.clone());
        inner.seen.insert(owned);
    }

    pub fn may_send(&self, chat: &str, now: Instant) -> bool {
        let inner = lock(&self.inner);
        if inner.banned_until.is_some_and(|until| now < until) {
            return false;
        }
        if inner.restricted && !inner.seen.contains(chat) {
            return false;
        }
        true
    }

    pub fn ensure_may_send(&self, chat: &str) -> BotResult<()> {
        if self.may_send(chat, Instant::now()) {
            return Ok(());
        }
        Err(BotError::WhatsApp(
            "pengiriman ditahan sementara oleh guard ban/timelock".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_temp_ban_and_reachout_timelock() {
        let t0 = Instant::now();
        let ban = BanState::new();
        ban.note_inbound("known@s.whatsapp.net");
        ban.on_reachout(Some(true));

        assert!(ban.may_send("known@s.whatsapp.net", t0));
        assert!(!ban.may_send("cold@s.whatsapp.net", t0));

        ban.on_temporary_ban(Duration::from_secs(30), t0);
        assert!(!ban.may_send("known@s.whatsapp.net", t0 + Duration::from_secs(10)));
        assert!(ban.may_send("known@s.whatsapp.net", t0 + Duration::from_secs(30)));
    }
}
