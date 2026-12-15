//! Target order for a routing model, with and without a target in cooldown.

use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion};
use kalgateway_core::RoutingStrategy;
use kalgateway_router::Router;
use kalgateway_runtime::{ResolvedRoute, ResolvedTarget};

fn route(strategy: RoutingStrategy) -> ResolvedRoute {
    ResolvedRoute {
        name: "chat".to_string(),
        strategy,
        targets: ["a", "b", "c", "d"]
            .iter()
            .map(|model| ResolvedTarget {
                pricing: None,
                model: (*model).to_string(),
                weight: 1,
            })
            .collect(),
        retries: 1,
        cooldown: Duration::from_secs(30),
    }
}

fn plan(c: &mut Criterion) {
    let router = Router::new();
    let priority = route(RoutingStrategy::Priority);
    let weighted = route(RoutingStrategy::WeightedRoundRobin);

    c.bench_function("router_plan_priority", |b| {
        b.iter(|| std::hint::black_box(router.plan(&priority)))
    });
    c.bench_function("router_plan_weighted", |b| {
        b.iter(|| std::hint::black_box(router.plan(&weighted)))
    });

    router.report_failure("a", Duration::from_secs(30));
    c.bench_function("router_plan_with_cooldown", |b| {
        b.iter(|| std::hint::black_box(router.plan(&priority)))
    });
}

criterion_group!(benches, plan);
criterion_main!(benches);
