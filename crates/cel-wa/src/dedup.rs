//! Bounded O(1) inbound deduplication to prevent duplicate execution on reconnect replays.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DEDUP_WINDOW: Duration = Duration::from_secs(30);
const PRUNE_INTERVAL: Duration = Duration::from_secs(10);
const MAX_ENTRIES: usize = 4096;

pub struct InboundDedup {
    inner: Mutex<Inner>,
}

struct Inner {
    seen: HashMap<String, Instant>,
    last_prune: Instant,
}

impl InboundDedup {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                seen: HashMap::new(),
                last_prune: Instant::now(),
            }),
        }
    }

    pub fn check_and_record(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(&prev) = inner.seen.get(key)
            && now.saturating_duration_since(prev) < DEDUP_WINDOW
        {
            return true;
        }

        if now.saturating_duration_since(inner.last_prune) >= PRUNE_INTERVAL
            || inner.seen.len() >= MAX_ENTRIES
        {
            inner.last_prune = now;
            inner
                .seen
                .retain(|_, ts| now.saturating_duration_since(*ts) < DEDUP_WINDOW);
            if inner.seen.len() >= MAX_ENTRIES {
                inner.seen.clear();
            }
        }

        inner.seen.insert(key.to_owned(), now);
        false
    }
}

impl Default for InboundDedup {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_duplicate_keys_and_allows_distinct() {
        let dedup = InboundDedup::new();
        assert!(!dedup.check_and_record("c1:u1:msg1"));
        assert!(dedup.check_and_record("c1:u1:msg1"));
        assert!(!dedup.check_and_record("c1:u1:msg2"));
    }
}
