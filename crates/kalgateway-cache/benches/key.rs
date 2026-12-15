//! The cache key, and a lookup that hits.

use std::time::{Duration, Instant};

use bytes::Bytes;
use criterion::{criterion_group, criterion_main, Criterion};
use kalgateway_cache::{Cache, Retention};
use serde_json::json;

fn key(c: &mut Criterion) {
    let body = json!({
        "model": "bench-model",
        "messages": [
            { "role": "system", "content": "You are a careful assistant for a support desk." },
            { "role": "user", "content": "Where is my order, and can I change the delivery address?" },
        ],
        "temperature": 0.2,
    });

    c.bench_function("cache_key", |b| {
        b.iter(|| {
            std::hint::black_box(Cache::key(
                "caller-1",
                "chat_completions",
                "bench-model",
                &body,
            ))
        })
    });

    let cache = Cache::new();
    let retention = Retention {
        ttl: Duration::from_secs(60),
        max_entries: 1000,
    };
    let now = Instant::now();
    let digest = Cache::key("caller-1", "chat_completions", "bench-model", &body);
    cache.insert(
        digest.clone(),
        200,
        "application/json".to_string(),
        Bytes::from_static(b"{\"ok\":true}"),
        retention,
        now,
    );

    c.bench_function("cache_get_hit", |b| {
        b.iter(|| std::hint::black_box(cache.get(&digest, now)))
    });
}

criterion_group!(benches, key);
criterion_main!(benches);
