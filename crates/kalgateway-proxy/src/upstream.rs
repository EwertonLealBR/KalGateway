//! Optional admission control per provider credential. A slot follows a response
//! through streaming and is released even if the caller disconnects.
use super::*;
use serde::Deserialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use tokio::sync::oneshot;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub min: u16,
    pub initial: u16,
    pub max: u16,
    pub target_ms: u64,
    #[serde(default)]
    pub max_queue: u16,
    #[serde(default)]
    pub queue_ms: u32,
}
impl Policy {
    pub fn valid(&self) -> bool {
        self.min > 0
            && self.min <= self.initial
            && self.initial <= self.max
            && self.target_ms > 0
            && (self.max_queue == 0) == (self.queue_ms == 0)
    }
}

#[derive(Default)]
struct Window {
    active: u16,
    limit: u16,
    waiters: VecDeque<Waiter>,
    queued: u64,
    wait_us: u64,
    observations: u64,
    response_us: u64,
    fast: u8,
    slow: u8,
    refused: u64,
    increases: u64,
    decreases: u64,
    throttled: u64,
}
struct Waiter {
    id: u64,
    started: Instant,
    ready: oneshot::Sender<bool>,
}
impl Window {
    // Reserve the free slot under the lock. Several releases can wake different
    // clients without waiting for the previous client to be scheduled.
    fn hand_off(&mut self) {
        if self.active < self.limit {
            if let Some(next) = self.waiters.pop_front() {
                self.active += 1;
                self.wait_us = self
                    .wait_us
                    .saturating_add(next.started.elapsed().as_micros() as u64);
                // Waiting owns the receiver until its drop handler has released the reservation.
                let _ = next.ready.send(self.active == self.limit);
            }
        }
    }
}

struct Gate {
    policy: Policy,
    window: Mutex<Window>,
}
impl Gate {
    fn lock(&self) -> std::sync::MutexGuard<'_, Window> {
        self.window.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn busy(&self) -> ApiError {
        self.lock().refused += 1;
        let mut error = ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "upstream_busy",
            "upstream capacity exhausted".into(),
        );
        error.retry_after = Some(1);
        error
    }
    fn permit(self: &Arc<Self>, saturated: bool) -> Arc<Permit> {
        Arc::new(Permit {
            gate: self.clone(),
            saturated,
            started: Instant::now(),
        })
    }

    async fn acquire(self: &Arc<Self>) -> Result<Arc<Permit>, ApiError> {
        let mut ticket = {
            let mut w = self.lock();
            if w.active < w.limit && w.waiters.is_empty() {
                w.active += 1;
                let saturated = w.active == w.limit;
                drop(w);
                return Ok(self.permit(saturated));
            }
            if w.waiters.len() >= usize::from(self.policy.max_queue) {
                drop(w);
                return Err(self.busy());
            }
            let (ready, signal) = oneshot::channel();
            w.queued += 1;
            let id = w.queued;
            w.waiters.push_back(Waiter {
                id,
                ready,
                started: Instant::now(),
            });
            Waiting {
                gate: self,
                id,
                signal,
                pending: true,
            }
        };
        let timeout = Duration::from_millis(self.policy.queue_ms.into());
        match tokio::time::timeout(timeout, &mut ticket.signal).await {
            Ok(Ok(saturated)) => {
                ticket.pending = false;
                Ok(self.permit(saturated))
            }
            _ => Err(self.busy()),
        }
    }
}

struct Waiting<'a> {
    gate: &'a Gate,
    id: u64,
    signal: oneshot::Receiver<bool>,
    pending: bool,
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.pending {
            let mut w = self.gate.lock();
            if let Some(index) = w.waiters.iter().position(|s| s.id == self.id) {
                w.waiters.remove(index);
            } else {
                // Cancelled after a grant but before the worker polled it.
                w.active -= 1;
                w.hand_off();
            }
        }
    }
}
pub(crate) struct Permit {
    gate: Arc<Gate>,
    saturated: bool,
    started: Instant,
}
impl Drop for Permit {
    fn drop(&mut self) {
        let mut w = self.gate.lock();
        w.active -= 1;
        w.hand_off();
    }
}
impl Permit {
    pub(crate) fn transport_error(permit: &Option<Arc<Self>>) {
        if let Some(slot) = permit {
            slot.observe(502);
        }
    }
    pub(crate) fn observe(&self, status: u16) {
        let p = &self.gate.policy;
        let mut w = self.gate.lock();
        let elapsed = self.started.elapsed();
        w.observations += 1;
        w.response_us = w.response_us.saturating_add(elapsed.as_micros() as u64);
        if status == 429 {
            w.throttled += 1;
        }
        if p.min == p.max {
            return;
        }
        let overload = status == 429 || status >= 500 || status == 408;
        if !overload && status >= 400 {
            return;
        }
        if overload || elapsed > Duration::from_millis(p.target_ms) {
            w.fast = 0;
            w.slow += 1;
            if overload || w.slow >= 4 {
                w.slow = 0;
                let limit = (w.limit / 2).max(p.min);
                if limit < w.limit {
                    w.limit = limit;
                    w.decreases += 1;
                }
            }
        } else {
            w.slow = 0;
            if self.saturated && w.limit < p.max {
                w.fast += 1;
                if w.fast >= 32 {
                    w.fast = 0;
                    w.limit += 1;
                    w.increases += 1;
                    w.hand_off();
                }
            }
        }
    }
}
pub struct Upstreams(BTreeMap<String, Arc<Gate>>);
impl Upstreams {
    pub fn new(config: &BTreeMap<String, Policy>) -> Self {
        Self(
            config
                .iter()
                .map(|(name, p)| {
                    (
                        name.clone(),
                        Arc::new(Gate {
                            policy: p.clone(),
                            window: Mutex::new(Window {
                                limit: p.initial,
                                ..Default::default()
                            }),
                        }),
                    )
                })
                .collect(),
        )
    }
    pub(crate) async fn acquire(&self, name: &str) -> Result<Option<Arc<Permit>>, ApiError> {
        match self.0.get(name) {
            Some(g) => g.acquire().await.map(Some),
            None => Ok(None),
        }
    }
    pub fn pressure(&self) -> (u64, u64) {
        self.0.values().fold((0, 0), |(refused, throttled), gate| {
            let w = gate.lock();
            (refused + w.refused, throttled + w.throttled)
        })
    }
    /// Aggregate only. Watch and Scope must not disclose provider names.
    pub fn summary(&self) -> Value {
        let mut active = 0u64;
        let mut limit = 0u64;
        let mut waiting = 0u64;
        let (mut queued, mut wait_us, mut observations, mut response_us) = (0u64, 0u64, 0u64, 0u64);
        let mut refused = 0;
        let mut increases = 0;
        let mut decreases = 0;
        let mut throttled = 0;
        for gate in self.0.values() {
            let w = gate.lock();
            active += u64::from(w.active);
            limit += u64::from(w.limit);
            waiting += w.waiters.len() as u64;
            queued += w.queued;
            wait_us += w.wait_us;
            observations += w.observations;
            response_us += w.response_us;
            refused += w.refused;
            increases += w.increases;
            decreases += w.decreases;
            throttled += w.throttled;
        }
        json!({"providers":self.0.len(),"active":active,"limit":limit,"waiting":waiting,"queued":queued,"wait_us":wait_us,"observations":observations,"response_us":response_us,"refused":refused,"increases":increases,"decreases":decreases,"throttled":throttled})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn gates(initial: u16, queue: u16) -> Upstreams {
        Upstreams::new(&BTreeMap::from([(
            "test".into(),
            Policy {
                min: 1,
                initial,
                max: 4,
                target_ms: 1000,
                max_queue: queue,
                queue_ms: if queue == 0 { 0 } else { 100 },
            },
        )]))
    }
    #[tokio::test]
    async fn overload_and_recovery_are_bounded() {
        let gates = gates(2, 0);
        let g = &gates.0["test"];
        let a = g.acquire().await.unwrap();
        let b = g.acquire().await.unwrap();
        assert!(g.acquire().await.is_err());
        assert!(gates.acquire("independent").await.unwrap().is_none());
        a.observe(429);
        drop(a);
        assert!(g.acquire().await.is_err());
        drop(b);
        for _ in 0..32 {
            g.acquire().await.unwrap().observe(200);
        }
        assert_eq!(g.lock().limit, 2);
        assert_eq!(g.lock().refused, 2);
        assert_eq!(g.lock().throttled, 1);
    }
    #[tokio::test]
    async fn waiting_has_a_deadline_and_releases_on_notification() {
        let gates = gates(1, 1);
        let g = &gates.0["test"];
        let first = g.acquire().await.unwrap();
        let (admitted, ()) = tokio::join!(g.acquire(), async {
            tokio::task::yield_now().await;
            drop(first);
        });
        let _second = admitted.unwrap();
        let denied = g.acquire().await.err().unwrap();
        assert_eq!(denied.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(g.lock().waiters.len(), 0);
        assert_eq!(g.lock().refused, 1);
    }
    #[tokio::test]
    async fn a_slow_streak_backs_off_without_interrupting_active_work() {
        let gates = gates(4, 0);
        let g = &gates.0["test"];
        let _long_stream = g.acquire().await.unwrap();
        for _ in 0..4 {
            let mut slot = g.acquire().await.unwrap();
            Arc::get_mut(&mut slot).unwrap().started = Instant::now() - Duration::from_secs(2);
            slot.observe(200);
        }
        assert_eq!(g.lock().limit, 2);
        assert_eq!(g.lock().active, 1);
        assert_eq!(g.lock().decreases, 1);
    }
    #[tokio::test]
    async fn cancelled_waiter_and_cloned_stream_release_capacity() {
        let gates = gates(1, 1);
        let g = &gates.0["test"];
        let stream = g.acquire().await.unwrap();
        let clone = stream.clone();
        drop(stream);
        let pending = tokio::spawn({
            let g = g.clone();
            async move { g.acquire().await }
        });
        tokio::task::yield_now().await;
        assert_eq!(g.lock().waiters.len(), 1);
        assert!(g.acquire().await.is_err());
        pending.abort();
        let _ = pending.await;
        assert_eq!(g.lock().waiters.len(), 0);
        drop(clone);
        assert!(g.acquire().await.is_ok());
    }
    #[tokio::test]
    async fn fifo_survives_cancellation_after_notification_and_prevents_barging() {
        let gates = gates(1, 3);
        let g = &gates.0["test"];
        let first = g.acquire().await.unwrap();
        let enqueue = || {
            let gate = g.clone();
            tokio::spawn(async move { gate.acquire().await.unwrap() })
        };
        let head = enqueue();
        tokio::task::yield_now().await;
        let next = enqueue();
        tokio::task::yield_now().await;
        drop(first);
        head.abort();
        let last = enqueue();
        assert!(head.await.is_err());
        let second = next.await.unwrap();
        assert!(!last.is_finished());
        drop(second);
        drop(last.await.unwrap());
        assert_eq!(g.lock().active, 0);
        assert_eq!(g.lock().queued, 3);
        assert!(g.lock().waiters.is_empty());
    }

    #[tokio::test]
    async fn queued_clients_use_all_released_slots() {
        let gates = gates(2, 2);
        let g = &gates.0["test"];
        let active = (g.acquire().await.unwrap(), g.acquire().await.unwrap());
        let (a, b, ()) = tokio::join!(g.acquire(), g.acquire(), async {
            tokio::task::yield_now().await;
            drop(active);
        });
        assert!(a.is_ok() && b.is_ok());
        assert_eq!(g.lock().active, 2);
    }
    #[tokio::test]
    async fn a_queue_respects_backoff_and_grants_new_capacity_on_recovery() {
        let gates = gates(2, 2);
        let g = &gates.0["test"];
        let first = g.acquire().await.unwrap();
        let second = g.acquire().await.unwrap();
        let pending = tokio::spawn({
            let gate = g.clone();
            async move { gate.acquire().await.unwrap() }
        });
        tokio::task::yield_now().await;
        first.observe(429);
        drop(first);
        assert_eq!(g.lock().waiters.len(), 1);
        assert_eq!(g.lock().active, 1);
        drop(second);
        let active = pending.await.unwrap();
        assert_eq!(g.lock().limit, 1);
        let extra = tokio::spawn({
            let gate = g.clone();
            async move { gate.acquire().await.unwrap() }
        });
        tokio::task::yield_now().await;
        g.lock().fast = 31;
        active.observe(200);
        let recovered = extra.await.unwrap();
        assert_eq!(g.lock().active, 2);
        assert_eq!(g.lock().limit, 2);
        drop((active, recovered));
        assert_eq!(g.lock().active, 0);
    }
}
