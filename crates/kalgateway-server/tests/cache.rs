//! End to end: answers kept for models that name a cache policy.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use kalgateway_core::SnapshotHandle;
use kalgateway_crypto::MasterKey;
use kalgateway_obs::Metrics;
use kalgateway_runtime::RuntimeHandle;
use kalgateway_server::app::{control_router, proxy_router, AppState, SharedState};
use kalgateway_server::poller::poll_once;
use kalgateway_store::{KalStore, LibsqlStore, StoreTarget};
use kalgateway_usage::UsageRecorder;
use serde_json::{json, Value};
use tokio::net::TcpListener;

const MASTER: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const ADMIN_TOKEN: &str = "admin-test-token";
const CACHE_HEADER: &str = "x-kalgateway-cache";

/// An upstream that records what it was sent and answers with a fixed reply.
#[derive(Clone)]
struct Fake {
    seen: Arc<Mutex<Vec<Value>>>,
    reply: String,
}

impl Fake {
    fn count(&self) -> usize {
        self.seen.lock().expect("lock").len()
    }
}

async fn fake_chat(State(fake): State<Fake>, Json(body): Json<Value>) -> Response {
    fake.seen.lock().expect("lock").push(body.clone());
    if body["stream"].as_bool().unwrap_or(false) {
        let chunk = json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "model": body["model"],
            "choices": [{ "index": 0, "delta": { "content": fake.reply } }],
        });
        let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
        return ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response();
    }
    Json(json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": body["model"],
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": fake.reply },
            "finish_reason": "stop",
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 },
    }))
    .into_response()
}

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    format!("http://{addr}")
}

struct Fixture {
    proxy: String,
    control: String,
    state: SharedState,
    usage: Arc<UsageRecorder>,
    upstream: Fake,
    _dir: tempfile::TempDir,
}

/// A gateway in front of a fake upstream, with one provider key and no models.
async fn fixture(reply: &str) -> Fixture {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("kalgateway.db");
    let store = LibsqlStore::open(&StoreTarget::Local {
        path: path.to_string_lossy().into_owned(),
    })
    .await
    .expect("open store");
    store.migrate().await.expect("migrate");
    let store: Arc<dyn KalStore> = Arc::new(store);

    let upstream = Fake {
        seen: Arc::new(Mutex::new(Vec::new())),
        reply: reply.to_string(),
    };
    let upstream_url = serve(
        Router::new()
            .route("/v1/chat/completions", post(fake_chat))
            .with_state(upstream.clone()),
    )
    .await;

    let usage = UsageRecorder::spawn(store.clone(), 50, Duration::from_secs(60));
    let state = Arc::new(
        AppState::new(
            store,
            SnapshotHandle::default(),
            RuntimeHandle::default(),
            Arc::new(Metrics::new("test")),
            Some(MasterKey::from_hex(MASTER).expect("master key")),
        )
        .with_usage(usage.clone()),
    );
    poll_once(&state).await;

    let proxy = serve(proxy_router(state.clone())).await;
    let control = serve(control_router(state.clone(), ADMIN_TOKEN.to_string())).await;

    let fixture = Fixture {
        proxy,
        control,
        state,
        usage,
        upstream,
        _dir: dir,
    };
    fixture
        .create(
            "/admin/v1/provider-keys",
            json!({
                "name": "pk",
                "provider": "openai_compatible",
                "base_url": format!("{upstream_url}/v1"),
                "api_key": "sk-upstream",
            }),
        )
        .await;
    fixture
}

impl Fixture {
    async fn admin(&self, method: reqwest::Method, path: &str, body: Value) -> (StatusCode, Value) {
        let response = reqwest::Client::new()
            .request(method, format!("{}{path}", self.control))
            .bearer_auth(ADMIN_TOKEN)
            .json(&body)
            .send()
            .await
            .expect("admin request");
        let status = response.status();
        let json = response.json().await.unwrap_or(Value::Null);
        (status, json)
    }

    async fn create(&self, path: &str, body: Value) {
        let (status, json) = self.admin(reqwest::Method::POST, path, body).await;
        assert_eq!(status, StatusCode::CREATED, "{path}: {json}");
    }

    async fn policy(&self, name: &str, spec: Value) {
        self.create(
            "/admin/v1/resources/cache_policy",
            json!({ "name": name, "spec": spec }),
        )
        .await;
    }

    async fn model(&self, name: &str, cache_policy: Option<&str>, guardrails: &[&str]) {
        let mut spec = json!({
            "provider_key": "pk",
            "upstream_model": "up-alpha",
            "guardrails": guardrails,
        });
        if let Some(policy) = cache_policy {
            spec["cache_policy"] = json!(policy);
        }
        self.create(
            "/admin/v1/resources/model",
            json!({ "name": name, "spec": spec }),
        )
        .await;
    }

    async fn route(&self, name: &str, target: &str) {
        self.create(
            "/admin/v1/resources/routing_model",
            json!({ "name": name, "spec": { "targets": [{ "model": target }] } }),
        )
        .await;
    }

    async fn caller_key(&self, name: &str, allowed: &[&str]) -> String {
        let (status, json) = self
            .admin(
                reqwest::Method::POST,
                "/admin/v1/api-keys",
                json!({ "name": name, "allowed_models": allowed }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{json}");
        json["key"].as_str().expect("plaintext key").to_string()
    }

    async fn reload(&self) {
        poll_once(&self.state).await;
    }

    async fn chat(&self, key: &str, model: &str, text: &str, stream: bool) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("{}/v1/chat/completions", self.proxy))
            .bearer_auth(key)
            .json(&json!({
                "model": model,
                "messages": [{ "role": "user", "content": text }],
                "stream": stream,
            }))
            .send()
            .await
            .expect("chat request")
    }

    async fn usage_events(&self) -> Vec<Value> {
        self.usage.flush().await;
        let (status, json) = self
            .admin(
                reqwest::Method::GET,
                "/admin/v1/usage?limit=50",
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        json["data"].as_array().expect("data").clone()
    }

    fn metrics(&self) -> String {
        self.state.metrics.encode_text()
    }
}

fn cache_header(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get(CACHE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

#[tokio::test]
async fn a_second_identical_call_is_answered_from_the_cache() {
    let fx = fixture("fine").await;
    fx.policy("answers", json!({ "ttl_ms": 60_000 })).await;
    fx.model("alpha", Some("answers"), &[]).await;
    let key = fx.caller_key("dev", &["alpha"]).await;
    fx.reload().await;

    let first = fx.chat(&key, "alpha", "hello", false).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(cache_header(&first).as_deref(), Some("miss"));
    let first_body: Value = first.json().await.expect("json");

    let second = fx.chat(&key, "alpha", "hello", false).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(cache_header(&second).as_deref(), Some("hit"));
    let second_body: Value = second.json().await.expect("json");

    assert_eq!(first_body, second_body, "the stored answer is replayed");
    assert_eq!(fx.upstream.count(), 1, "the upstream was called once");

    let text = fx.metrics();
    assert!(text.contains("kalgateway_cache_hits_total 1"), "{text}");
    assert!(text.contains("kalgateway_cache_misses_total 1"), "{text}");

    let events = fx.usage_events().await;
    assert_eq!(events.len(), 1, "a hit costs nothing upstream: {events:?}");
}

#[tokio::test]
async fn a_different_request_is_not_answered_from_the_cache() {
    let fx = fixture("fine").await;
    fx.policy("answers", json!({ "ttl_ms": 60_000 })).await;
    fx.model("alpha", Some("answers"), &[]).await;
    let key = fx.caller_key("dev", &["alpha"]).await;
    fx.reload().await;

    fx.chat(&key, "alpha", "hello", false).await;
    let other = fx.chat(&key, "alpha", "goodbye", false).await;
    assert_eq!(cache_header(&other).as_deref(), Some("miss"));
    assert_eq!(fx.upstream.count(), 2);
}

#[tokio::test]
async fn field_order_does_not_matter_to_the_cache() {
    let fx = fixture("fine").await;
    fx.policy("answers", json!({ "ttl_ms": 60_000 })).await;
    fx.model("alpha", Some("answers"), &[]).await;
    let key = fx.caller_key("dev", &["alpha"]).await;
    fx.reload().await;

    let client = reqwest::Client::new();
    let url = format!("{}/v1/chat/completions", fx.proxy);
    let first = client
        .post(&url)
        .bearer_auth(&key)
        .json(&json!({ "model": "alpha", "messages": [{ "role": "user", "content": "hello" }] }))
        .send()
        .await
        .expect("first");
    assert_eq!(cache_header(&first).as_deref(), Some("miss"));

    let second = client
        .post(&url)
        .bearer_auth(&key)
        .json(&json!({ "messages": [{ "content": "hello", "role": "user" }], "model": "alpha" }))
        .send()
        .await
        .expect("second");
    assert_eq!(cache_header(&second).as_deref(), Some("hit"));
    assert_eq!(fx.upstream.count(), 1);
}

#[tokio::test]
async fn each_caller_key_keeps_its_own_answers() {
    let fx = fixture("fine").await;
    fx.policy("answers", json!({ "ttl_ms": 60_000 })).await;
    fx.model("alpha", Some("answers"), &[]).await;
    let first = fx.caller_key("one", &["alpha"]).await;
    let second = fx.caller_key("two", &["alpha"]).await;
    fx.reload().await;

    fx.chat(&first, "alpha", "hello", false).await;
    let other = fx.chat(&second, "alpha", "hello", false).await;
    assert_eq!(cache_header(&other).as_deref(), Some("miss"));
    assert_eq!(
        fx.upstream.count(),
        2,
        "callers do not see each other's answers"
    );
}

#[tokio::test]
async fn a_global_policy_shares_answers_between_callers() {
    let fx = fixture("fine").await;
    fx.policy("shared", json!({ "ttl_ms": 60_000, "scope": "global" }))
        .await;
    fx.model("alpha", Some("shared"), &[]).await;
    let first = fx.caller_key("one", &["alpha"]).await;
    let second = fx.caller_key("two", &["alpha"]).await;
    fx.reload().await;

    fx.chat(&first, "alpha", "hello", false).await;
    let other = fx.chat(&second, "alpha", "hello", false).await;
    assert_eq!(cache_header(&other).as_deref(), Some("hit"));
    assert_eq!(fx.upstream.count(), 1);
}

#[tokio::test]
async fn an_expired_answer_is_fetched_again() {
    let fx = fixture("fine").await;
    fx.policy("brief", json!({ "ttl_ms": 1 })).await;
    fx.model("alpha", Some("brief"), &[]).await;
    let key = fx.caller_key("dev", &["alpha"]).await;
    fx.reload().await;

    fx.chat(&key, "alpha", "hello", false).await;
    tokio::time::sleep(Duration::from_millis(25)).await;
    let later = fx.chat(&key, "alpha", "hello", false).await;
    assert_eq!(cache_header(&later).as_deref(), Some("miss"));
    assert_eq!(fx.upstream.count(), 2);
}

#[tokio::test]
async fn streaming_calls_are_never_cached() {
    let fx = fixture("fine").await;
    fx.policy("answers", json!({ "ttl_ms": 60_000 })).await;
    fx.model("alpha", Some("answers"), &[]).await;
    let key = fx.caller_key("dev", &["alpha"]).await;
    fx.reload().await;

    let first = fx.chat(&key, "alpha", "hello", true).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(cache_header(&first), None);
    let first_text = first.text().await.expect("stream");

    let second = fx.chat(&key, "alpha", "hello", true).await;
    assert_eq!(cache_header(&second), None);
    let second_text = second.text().await.expect("stream");

    assert!(first_text.contains("fine"), "{first_text}");
    assert_eq!(fx.upstream.count(), 2, "every stream is relayed live");
    assert_eq!(second_text, first_text);
}

#[tokio::test]
async fn a_routing_model_is_never_cached() {
    let fx = fixture("fine").await;
    fx.policy("answers", json!({ "ttl_ms": 60_000 })).await;
    fx.model("alpha", Some("answers"), &[]).await;
    fx.route("bundle", "alpha").await;
    let key = fx.caller_key("dev", &["alpha", "bundle"]).await;
    fx.reload().await;

    let first = fx.chat(&key, "bundle", "hello", false).await;
    assert_eq!(cache_header(&first), None);
    let second = fx.chat(&key, "bundle", "hello", false).await;
    assert_eq!(cache_header(&second), None);
    assert_eq!(
        fx.upstream.count(),
        2,
        "a route may pick another target next time"
    );
}

#[tokio::test]
async fn output_guardrails_still_apply_to_a_cached_answer() {
    let fx = fixture("here is the key sk-abc123").await;
    fx.policy("answers", json!({ "ttl_ms": 60_000 })).await;
    fx.create(
        "/admin/v1/resources/guardrail",
        json!({
            "name": "leaks",
            "spec": {
                "output": [{ "name": "key", "matcher": "regex", "pattern": "sk-[a-z0-9]+", "action": "block" }],
            },
        }),
    )
    .await;
    fx.model("alpha", Some("answers"), &["leaks"]).await;
    let key = fx.caller_key("dev", &["alpha"]).await;
    fx.reload().await;

    let first = fx.chat(&key, "alpha", "hello", false).await;
    assert_eq!(first.status(), StatusCode::FORBIDDEN);

    let second = fx.chat(&key, "alpha", "hello", false).await;
    assert_eq!(
        second.status(),
        StatusCode::FORBIDDEN,
        "the stored body is checked too"
    );
    assert_eq!(fx.upstream.count(), 1);
    let text = fx.metrics();
    assert!(text.contains("kalgateway_cache_hits_total 1"), "{text}");
}

#[tokio::test]
async fn a_model_without_a_policy_is_never_cached() {
    let fx = fixture("fine").await;
    fx.model("alpha", None, &[]).await;
    let key = fx.caller_key("dev", &["alpha"]).await;
    fx.reload().await;

    let first = fx.chat(&key, "alpha", "hello", false).await;
    assert_eq!(cache_header(&first), None);
    fx.chat(&key, "alpha", "hello", false).await;
    assert_eq!(fx.upstream.count(), 2);
    assert!(!fx.metrics().contains("kalgateway_cache_hits_total 1"));
}

#[tokio::test]
async fn a_model_cannot_name_a_cache_policy_that_does_not_exist() {
    let fx = fixture("fine").await;
    let (status, json) = fx
        .admin(
            reqwest::Method::POST,
            "/admin/v1/resources/model",
            json!({
                "name": "alpha",
                "spec": {
                    "provider_key": "pk",
                    "upstream_model": "up-alpha",
                    "cache_policy": "missing",
                },
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
}

#[tokio::test]
async fn a_policy_without_a_usable_ttl_is_refused() {
    let fx = fixture("fine").await;
    for spec in [
        json!({ "ttl_ms": 0 }),
        json!({ "ttl_ms": 60_000, "max_entries": 0 }),
        json!({ "ttl_ms": 60_000, "scope": "everyone" }),
    ] {
        let (status, json) = fx
            .admin(
                reqwest::Method::POST,
                "/admin/v1/resources/cache_policy",
                json!({ "name": "broken", "spec": spec }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    }
}
