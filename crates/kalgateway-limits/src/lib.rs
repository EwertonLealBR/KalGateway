//! In-process rate and token limits.
//!
//! Fixed one-minute windows, counted per caller key and client-facing model.
//! Request counts are checked before the call. Token counts are only known
//! after it, so a token limit rejects a call once the window has already used
//! its budget, and every completed call adds what it spent.
//!
//! Counters live in this process. With several gateways each enforces its own
//! share, so a limit is a per-gateway limit.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::Mutex;

use kalgateway_runtime::Limits;

/// Why a call was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Requests,
    Tokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Reject {
        reason: Rejection,
        /// Whole seconds until the window rolls over.
        retry_after_secs: u64,
    },
}

#[derive(Default)]
struct Window {
    minute: u64,
    requests: u64,
    tokens: u64,
}

const SHARDS: usize = 32;
type Windows = HashMap<String, HashMap<String, Window>>;

#[derive(Default)]
pub struct Limiter {
    windows: [Mutex<Windows>; SHARDS],
    hash: RandomState,
}

impl Limiter {
    pub fn new() -> Self {
        Self::default()
    }

    fn with_window<R>(
        &self,
        key: &str,
        model: &str,
        now: u64,
        update: impl FnOnce(&mut Window) -> R,
    ) -> R {
        let index = self.hash.hash_one((key, model)) as usize % SHARDS;
        let mut shard = self.windows[index]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Borrow common keys. Only allocate strings on first use.
        let window = match shard.get_mut(key).and_then(|models| models.get_mut(model)) {
            Some(w) => w,
            None => shard
                .entry(key.to_owned())
                .or_default()
                .entry(model.to_owned())
                .or_default(),
        };
        let minute = now / 60;
        if minute > window.minute {
            *window = Window {
                minute,
                ..Default::default()
            };
        }
        update(window)
    }

    /// Decide whether this call may go ahead, and count it if it may.
    pub fn check(&self, key_id: &str, model: &str, limits: &Limits, now_secs: u64) -> Decision {
        self.with_window(key_id, model, now_secs, |window| {
            let retry_after_secs = 60 - (now_secs % 60);
            if let Some(limit) = limits.requests_per_minute {
                if window.requests >= limit {
                    return Decision::Reject {
                        reason: Rejection::Requests,
                        retry_after_secs,
                    };
                }
            }
            if let Some(limit) = limits.tokens_per_minute {
                if window.tokens >= limit {
                    return Decision::Reject {
                        reason: Rejection::Tokens,
                        retry_after_secs,
                    };
                }
            }

            window.requests += 1;
            Decision::Allow
        })
    }

    /// Add what a completed call spent.
    pub fn record_tokens(&self, key_id: &str, model: &str, tokens: u64, now_secs: u64) {
        self.with_window(key_id, model, now_secs, |window| {
            window.tokens = window.tokens.saturating_add(tokens);
        });
    }

    /// Drop windows that are no longer current.
    pub fn forget_stale(&self, now_secs: u64) {
        let minute = now_secs / 60;
        for shard in &self.windows {
            shard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|_, models| {
                    models.retain(|_, w| w.minute >= minute);
                    !models.is_empty()
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Decision, Limiter, Rejection};
    use kalgateway_runtime::Limits;

    #[test]
    fn concurrent_requests_cannot_exceed_one_window() {
        let limiter = Limiter::new();
        let policy = limits(Some(101), None);
        std::thread::scope(|s| {
            let threads: Vec<_> = (0..16)
                .map(|_| {
                    s.spawn(|| {
                        (0..100)
                            .filter(|_| {
                                limiter.check("caller", "alias", &policy, 60) == Decision::Allow
                            })
                            .count()
                    })
                })
                .collect();
            assert_eq!(
                threads
                    .into_iter()
                    .map(|t| t.join().unwrap())
                    .sum::<usize>(),
                101
            );
        });
        assert_eq!(
            limiter.check("caller", "other", &policy, 60),
            Decision::Allow
        );
    }

    fn limits(requests: Option<u64>, tokens: Option<u64>) -> Limits {
        Limits {
            requests_per_minute: requests,
            tokens_per_minute: tokens,
        }
    }

    #[test]
    fn a_request_limit_counts_down_to_the_minute() {
        let limiter = Limiter::new();
        let policy = limits(Some(2), None);

        assert_eq!(limiter.check("k", "m", &policy, 10), Decision::Allow);
        assert_eq!(limiter.check("k", "m", &policy, 11), Decision::Allow);
        assert_eq!(
            limiter.check("k", "m", &policy, 12),
            Decision::Reject {
                reason: Rejection::Requests,
                retry_after_secs: 48,
            }
        );
        assert_eq!(
            limiter.check("k", "m", &policy, 59),
            Decision::Reject {
                reason: Rejection::Requests,
                retry_after_secs: 1,
            }
        );
    }

    #[test]
    fn a_new_minute_starts_a_new_window() {
        let limiter = Limiter::new();
        let policy = limits(Some(1), None);

        assert_eq!(limiter.check("k", "m", &policy, 59), Decision::Allow);
        assert!(matches!(
            limiter.check("k", "m", &policy, 59),
            Decision::Reject { .. }
        ));
        assert_eq!(limiter.check("k", "m", &policy, 60), Decision::Allow);
    }

    #[test]
    fn a_rejected_call_does_not_spend_the_request_budget() {
        let limiter = Limiter::new();
        let with_tokens = limits(Some(2), Some(10));
        let requests_only = limits(Some(2), None);

        assert_eq!(limiter.check("k", "m", &with_tokens, 0), Decision::Allow);
        limiter.record_tokens("k", "m", 10, 0);
        assert!(matches!(
            limiter.check("k", "m", &with_tokens, 1),
            Decision::Reject {
                reason: Rejection::Tokens,
                ..
            }
        ));

        // One request was spent. The refused call must not have spent a second,
        // so exactly one slot is left in this minute.
        assert_eq!(limiter.check("k", "m", &requests_only, 2), Decision::Allow);
        assert!(matches!(
            limiter.check("k", "m", &requests_only, 3),
            Decision::Reject {
                reason: Rejection::Requests,
                ..
            }
        ));
    }

    #[test]
    fn a_token_limit_rejects_until_the_window_rolls() {
        let limiter = Limiter::new();
        let policy = limits(None, Some(10));

        assert_eq!(limiter.check("k", "m", &policy, 0), Decision::Allow);
        limiter.record_tokens("k", "m", 10, 0);
        assert!(matches!(
            limiter.check("k", "m", &policy, 1),
            Decision::Reject {
                reason: Rejection::Tokens,
                ..
            }
        ));
        assert_eq!(
            limiter.check("k", "m", &policy, 60),
            Decision::Allow,
            "a new minute starts fresh"
        );
    }

    #[test]
    fn keys_and_models_are_counted_separately() {
        let limiter = Limiter::new();
        let policy = limits(Some(1), None);

        assert_eq!(limiter.check("k1", "m", &policy, 0), Decision::Allow);
        assert_eq!(limiter.check("k2", "m", &policy, 0), Decision::Allow);
        assert_eq!(limiter.check("k1", "other", &policy, 0), Decision::Allow);
        assert!(matches!(
            limiter.check("k1", "m", &policy, 0),
            Decision::Reject { .. }
        ));
    }

    #[test]
    fn tokens_accumulate_across_calls() {
        let limiter = Limiter::new();
        let policy = limits(None, Some(100));

        limiter.record_tokens("k", "m", 60, 0);
        assert_eq!(limiter.check("k", "m", &policy, 1), Decision::Allow);
        limiter.record_tokens("k", "m", 60, 2);
        assert!(matches!(
            limiter.check("k", "m", &policy, 3),
            Decision::Reject {
                reason: Rejection::Tokens,
                ..
            }
        ));
    }

    #[test]
    fn stale_windows_are_forgotten() {
        let limiter = Limiter::new();
        let policy = limits(Some(1), None);

        assert_eq!(limiter.check("k", "m", &policy, 0), Decision::Allow);
        limiter.forget_stale(120);
        assert_eq!(limiter.check("k", "m", &policy, 120), Decision::Allow);
    }
}
