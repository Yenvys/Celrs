//! Per-(group, requester/sender) token buckets preventing retry & decrypt-failure storms.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use whatsapp_rust::{
    DecryptFailureAdmission, DecryptFailureContext, DecryptFailureDecision, Jid, RetryAdmission,
    RetryContext, RetryDecision,
};

const INITIAL_BURST: f64 = 2.0;
const REFILL_PER_HOUR: f64 = 6.0;
const MAX_TRACKED_PAIRS: usize = 8192;
const IDLE_EVICT_SECS: u64 = 3600;

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn try_consume(&mut self, now: Instant, burst: f64, refill_per_sec: f64) -> bool {
        let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();
        self.tokens = (self.tokens + elapsed * refill_per_sec).min(burst);
        self.last_refill = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

struct PairGate {
    buckets: Mutex<HashMap<(String, String), TokenBucket>>,
    dropped_count: AtomicU64,
}

impl PairGate {
    fn new() -> Self {
        Self {
            buckets: Mutex::new(HashMap::new()),
            dropped_count: AtomicU64::new(0),
        }
    }

    fn admit(&self, chat: &Jid, peer: &Jid) -> bool {
        let now = Instant::now();
        let key = (chat.user.to_string(), peer.user.to_string());
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());

        if buckets.len() >= MAX_TRACKED_PAIRS {
            let idle_cutoff = Duration::from_secs(IDLE_EVICT_SECS);
            buckets.retain(|_, b| now.saturating_duration_since(b.last_refill) < idle_cutoff);
        }

        // Fail-open when tracked pairs remain saturated with active entries.
        if !buckets.contains_key(&key) && buckets.len() >= MAX_TRACKED_PAIRS {
            return true;
        }

        let allowed = buckets
            .entry(key)
            .or_insert_with(|| TokenBucket {
                tokens: INITIAL_BURST,
                last_refill: now,
            })
            .try_consume(now, INITIAL_BURST, REFILL_PER_HOUR / 3600.0);
        drop(buckets);

        if !allowed {
            self.dropped_count.fetch_add(1, Ordering::Relaxed);
        }
        allowed
    }

    #[cfg(test)]
    fn dropped_total(&self) -> u64 {
        self.dropped_count.load(Ordering::Relaxed)
    }
}

pub struct RetryPolicy(PairGate);
pub struct DecryptPolicy(PairGate);

impl RetryAdmission for RetryPolicy {
    fn decide(&self, context: &RetryContext<'_>) -> RetryDecision {
        if self.0.admit(context.chat, context.requester) {
            RetryDecision::Accept
        } else {
            RetryDecision::Drop
        }
    }
}

impl DecryptFailureAdmission for DecryptPolicy {
    fn decide(&self, context: &DecryptFailureContext<'_>) -> DecryptFailureDecision {
        if self.0.admit(context.chat, context.sender) {
            DecryptFailureDecision::RequestRetry
        } else {
            DecryptFailureDecision::AcknowledgeWithoutRetry
        }
    }
}

pub fn policy() -> Arc<dyn RetryAdmission> {
    Arc::new(RetryPolicy(PairGate::new()))
}

pub fn decrypt_policy() -> Arc<dyn DecryptFailureAdmission> {
    Arc::new(DecryptPolicy(PairGate::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_pair_after_burst_and_allows_others() {
        let gate = PairGate::new();
        let group: Jid = "12345@g.us".parse().unwrap();
        let alice: Jid = "111@lid".parse().unwrap();
        let bob: Jid = "222@lid".parse().unwrap();

        assert!(gate.admit(&group, &alice));
        assert!(gate.admit(&group, &alice));
        assert!(!gate.admit(&group, &alice));
        assert_eq!(gate.dropped_total(), 1);
        assert!(gate.admit(&group, &bob));
    }
}
