//! One limit decision, and the token accounting that follows a call.

use criterion::{criterion_group, criterion_main, Criterion};
use kalgateway_limits::{Decision, Limiter};
use kalgateway_runtime::Limits;

fn check(c: &mut Criterion) {
    let limiter = Limiter::new();
    let policy = Limits {
        requests_per_minute: Some(1_000_000),
        tokens_per_minute: Some(1_000_000),
    };

    c.bench_function("limits_check", |b| {
        b.iter(|| {
            std::hint::black_box(limiter.check("key-1", "bench-model", &policy, 1_700_000_000))
        })
    });

    let now = 1_700_000_000;
    c.bench_function("limits_record_tokens", |b| {
        b.iter(|| limiter.record_tokens("key-1", "bench-model", 15, now))
    });

    let refused = Limiter::new();
    let strict = Limits {
        requests_per_minute: Some(1),
        tokens_per_minute: None,
    };
    assert_eq!(
        refused.check("key-1", "bench-model", &strict, now),
        Decision::Allow
    );
    c.bench_function("limits_check_refused", |b| {
        b.iter(|| std::hint::black_box(refused.check("key-1", "bench-model", &strict, now)))
    });
}

criterion_group!(benches, check);
criterion_main!(benches);
