//! Target selection for routing models.
//!
//! A routing model names several models. For one request the router decides
//! the order to try them in: targets that are not cooling down first, the rest
//! last, and within each group the order the strategy asks for. A failure puts
//! a target in cooldown; a success clears it.
//!
//! State is per process. With several gateways, each keeps its own weights and
//! cooldowns, so distribution is even in aggregate rather than exact per
//! request.

use arc_swap::ArcSwap;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kalgateway_core::RoutingStrategy;
use kalgateway_runtime::ResolvedRoute;

/// Upstream statuses worth trying another target for.
pub fn is_retryable(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

const SAMPLE_TTL: Duration = Duration::from_secs(60);

#[derive(Default, Clone, Copy)]
struct Health {
    until: Option<Instant>,
    failures: Option<(Instant, u32)>,
    latency: Option<(Instant, Duration)>,
}
impl Health {
    fn failures(self, now: Instant) -> u32 {
        self.failures
            .filter(|(at, _)| now.saturating_duration_since(*at) < SAMPLE_TTL)
            .map_or(0, |(_, n)| n)
    }
    fn latency(self, now: Instant) -> Option<Duration> {
        self.latency
            .filter(|(at, _)| now.saturating_duration_since(*at) < SAMPLE_TTL)
            .map(|(_, d)| d)
    }
}

#[derive(Default)]
struct TargetStats {
    active: AtomicU64,
    health: Mutex<Health>,
}

pub struct Lease(Arc<TargetStats>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

// Only a new model or route needs a copy-on-write update. The read side
// never waits for an unrelated route to finish ranking its candidates.
type Index<T> = ArcSwap<HashMap<String, Arc<T>>>;
fn entry<T: Default>(index: &Index<T>, name: &str) -> Arc<T> {
    if let Some(hit) = index.load().get(name) {
        return hit.clone();
    }
    index.rcu(|old| {
        let mut next = Arc::clone(old);
        Arc::make_mut(&mut next).entry(name.to_owned()).or_default();
        next
    });
    index.load()[name].clone()
}

#[derive(Default)]
pub struct Router {
    stats: Index<TargetStats>,
    weights: Index<Mutex<Vec<i64>>>,
}
impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn plan(&self, route: &ResolvedRoute) -> Vec<String> {
        let now = Instant::now();
        let stats = self.stats.load();
        // Snapshot scores once so that an in-flight change cannot break the comparator.
        let scores: Vec<_> = route
            .targets
            .iter()
            .map(|t| {
                let (health, active) = stats
                    .get(&t.model)
                    .map(|v| {
                        (
                            *v.health.lock().unwrap_or_else(|e| e.into_inner()),
                            v.active.load(Ordering::Relaxed),
                        )
                    })
                    .unwrap_or_default();
                (health, active)
            })
            .collect();
        let mut ranked: Vec<usize> = (0..route.targets.len()).collect();
        let cooling = |i: usize| scores[i].0.until.is_some_and(|until| until > now);
        if route.strategy == RoutingStrategy::WeightedRoundRobin {
            let (healthy, cold): (Vec<_>, Vec<_>) = ranked.into_iter().partition(|i| !cooling(*i));
            let weights = entry(&self.weights, &route.name);
            let mut weights = weights.lock().unwrap_or_else(|e| e.into_inner());
            weights.resize(route.targets.len(), 0);
            ranked = weighted(route, &mut weights, &healthy);
            ranked.extend(weighted(route, &mut weights, &cold));
        } else {
            ranked.sort_by(|&a, &b| {
                cooling(a).cmp(&cooling(b)).then_with(|| {
                    let price = |i: usize| {
                        let p = route.targets[i].pricing;
                        (p.is_none(), p.map(|p| p.cost_micros(1000, 1000)))
                    };
                    let load = |i: usize| u128::from(scores[i].1) + 1;
                    let weight = |i: usize| u128::from(route.targets[i].weight);
                    match route.strategy {
                        RoutingStrategy::Priority => a.cmp(&b),
                        RoutingStrategy::Health => {
                            scores[a].0.failures(now).cmp(&scores[b].0.failures(now))
                        }
                        RoutingStrategy::Latency => {
                            scores[a].0.latency(now).cmp(&scores[b].0.latency(now))
                        }
                        RoutingStrategy::Cost => price(a).cmp(&price(b)),
                        RoutingStrategy::Capacity => {
                            (load(a) * weight(b)).cmp(&(load(b) * weight(a)))
                        }
                        RoutingStrategy::WeightedRoundRobin => unreachable!(),
                    }
                })
            });
        }
        ranked
            .into_iter()
            .map(|i| route.targets[i].model.clone())
            .collect()
    }

    pub fn begin(&self, model: &str) -> Arc<Lease> {
        let stats = entry(&self.stats, model);
        stats.active.fetch_add(1, Ordering::Relaxed);
        Arc::new(Lease(stats))
    }
    pub fn observe_latency(&self, model: &str, elapsed: Duration) {
        let stats = entry(&self.stats, model);
        let mut h = stats.health.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let value = h
            .latency(now)
            .map_or(elapsed, |old| old - old / 4 + elapsed / 4);
        h.latency = Some((now, value));
    }
    pub fn report_success(&self, model: &str) {
        if let Some(stats) = self.stats.load().get(model) {
            let mut h = stats.health.lock().unwrap_or_else(|e| e.into_inner());
            h.until = None;
            h.failures = None;
        }
    }
    pub fn report_failure(&self, model: &str, cooldown: Duration) {
        let stats = entry(&self.stats, model);
        let mut h = stats.health.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        h.failures = Some((now, h.failures(now).saturating_add(1)));
        if !cooldown.is_zero() {
            h.until = Some(now + cooldown);
        }
    }
}

fn weighted(route: &ResolvedRoute, weights: &mut [i64], candidates: &[usize]) -> Vec<usize> {
    if candidates.is_empty() {
        return vec![];
    }
    // Advance the weights once, for the target this request will use first.
    // Ordering the rest must not move the state, or one request would count as
    // several in the rotation.
    let head = pick_weighted(route, weights, candidates, true);
    let mut order = vec![head];
    let mut rest: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|index| *index != head)
        .collect();
    while !rest.is_empty() {
        let next = pick_weighted(route, weights, &rest, false);
        order.push(next);
        rest.retain(|index| *index != next);
    }
    order
}

fn pick_weighted(
    route: &ResolvedRoute,
    weights: &mut [i64],
    candidates: &[usize],
    advance: bool,
) -> usize {
    let mut best = candidates[0];
    for index in candidates {
        if advance {
            weights[*index] += i64::from(route.targets[*index].weight);
        }
        if weights[*index] > weights[best] {
            best = *index;
        }
    }
    if advance {
        let total: i64 = candidates
            .iter()
            .map(|index| i64::from(route.targets[*index].weight))
            .sum();
        weights[best] -= total;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::{is_retryable, Router};
    use kalgateway_core::RoutingStrategy;
    use kalgateway_runtime::{ResolvedRoute, ResolvedTarget};
    use std::time::Duration;

    #[test]
    fn concurrent_route_updates_keep_weighted_order_and_release_slots() {
        let router = Router::new();
        let plan = route(
            "group",
            RoutingStrategy::WeightedRoundRobin,
            &[("a", 1), ("b", 3)],
        );
        std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        let mut first = 0;
                        for _ in 0..100 {
                            let ranked = router.plan(&plan);
                            let _slot = router.begin(&ranked[0]);
                            first += usize::from(ranked[0] == "a");
                        }
                        first
                    })
                })
                .collect();
            assert_eq!(
                threads
                    .into_iter()
                    .map(|t| t.join().unwrap())
                    .sum::<usize>(),
                200
            );
        });
        for stats in router.stats.load().values() {
            assert_eq!(stats.active.load(std::sync::atomic::Ordering::Relaxed), 0);
        }
    }
    fn route(name: &str, strategy: RoutingStrategy, targets: &[(&str, u32)]) -> ResolvedRoute {
        ResolvedRoute {
            name: name.to_string(),
            strategy,
            targets: targets
                .iter()
                .map(|(model, weight)| ResolvedTarget {
                    pricing: None,
                    model: model.to_string(),
                    weight: *weight,
                })
                .collect(),
            retries: 1,
            cooldown: Duration::from_secs(30),
        }
    }

    #[test]
    fn adaptive_ranking_respects_cooldown_and_releases_capacity() {
        let router = std::sync::Arc::new(Router::new());
        let mut r = route("chat", RoutingStrategy::Health, &[("a", 1), ("b", 1)]);
        router.report_failure("a", Duration::ZERO);
        assert_eq!(router.plan(&r), ["b", "a"]);
        router.report_success("a");
        assert_eq!(router.plan(&r), ["a", "b"]);
        r.strategy = RoutingStrategy::Latency;
        router.observe_latency("a", Duration::from_millis(80));
        assert_eq!(router.plan(&r), ["b", "a"]);
        router.observe_latency("b", Duration::from_millis(20));
        assert_eq!(router.plan(&r), ["b", "a"]);
        r.strategy = RoutingStrategy::Capacity;
        let hold = router.begin("a");
        assert_eq!(router.plan(&r), ["b", "a"]);
        drop(hold);
        assert_eq!(router.plan(&r), ["a", "b"]);
        r.strategy = RoutingStrategy::Cost;
        r.targets[1].pricing = Some(kalgateway_core::Pricing {
            input_micros_per_1k: 1,
            output_micros_per_1k: 2,
        });
        assert_eq!(router.plan(&r), ["b", "a"]);
        router.report_failure("b", Duration::from_secs(60));
        assert_eq!(router.plan(&r), ["a", "b"]);
    }

    #[test]
    fn priority_keeps_declaration_order() {
        let router = Router::new();
        let route = route(
            "chat",
            RoutingStrategy::Priority,
            &[("a", 1), ("b", 1), ("c", 1)],
        );
        assert_eq!(router.plan(&route), vec!["a", "b", "c"]);
    }

    #[test]
    fn cooling_targets_move_to_the_back() {
        let router = Router::new();
        let route = route("chat", RoutingStrategy::Priority, &[("a", 1), ("b", 1)]);

        router.report_failure("a", Duration::from_secs(30));
        assert_eq!(router.plan(&route), vec!["b", "a"]);

        router.report_success("a");
        assert_eq!(router.plan(&route), vec!["a", "b"]);
    }

    #[test]
    fn a_zero_cooldown_never_hides_a_target() {
        let router = Router::new();
        let route = route("chat", RoutingStrategy::Priority, &[("a", 1), ("b", 1)]);
        router.report_failure("a", Duration::ZERO);
        assert_eq!(router.plan(&route), vec!["a", "b"]);
    }

    #[test]
    fn weights_are_followed_across_requests() {
        let router = Router::new();
        let route = route(
            "chat",
            RoutingStrategy::WeightedRoundRobin,
            &[("a", 3), ("b", 1)],
        );
        let picks: Vec<String> = (0..4).map(|_| router.plan(&route)[0].clone()).collect();
        assert_eq!(
            picks,
            vec!["a", "a", "b", "a"],
            "three to one over four calls"
        );
    }

    #[test]
    fn every_target_still_appears_in_the_plan() {
        let router = Router::new();
        let route = route(
            "chat",
            RoutingStrategy::WeightedRoundRobin,
            &[("a", 5), ("b", 1), ("c", 1)],
        );
        let plan = router.plan(&route);
        assert_eq!(plan.len(), 3);
        assert!(plan.contains(&"a".to_string()));
        assert!(plan.contains(&"b".to_string()));
        assert!(plan.contains(&"c".to_string()));
    }

    #[test]
    fn retryable_statuses_are_the_transient_ones() {
        assert!(is_retryable(408));
        assert!(is_retryable(429));
        assert!(is_retryable(500));
        assert!(is_retryable(503));
        assert!(!is_retryable(200));
        assert!(!is_retryable(400));
        assert!(!is_retryable(401));
        assert!(!is_retryable(404));
    }
}
