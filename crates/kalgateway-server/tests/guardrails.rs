//! End to end: guardrails on what clients send and what upstreams answer.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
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

/// An upstream that records what it was sent and answers with a fixed reply.
#[derive(Clone)]
struct Fake {
    seen: Arc<Mutex<Vec<Value>>>,
    reply: String,
}

impl Fake {
    fn bodies(&self) -> Vec<Value> {
        self.seen.lock().expect("lock").clone()
    }

    fn count(&self) -> usize {
        self.seen.lock().expect("lock").len()
    }
}

async fn fake_chat(State(fake): State<Fake>, Json(body): Json<Value>) -> Response {
    fake.seen.lock().expect("lock").push(body.clone());
    if fake.reply == "unexpected-stream" {
        return ([("content-type", "Text/Event-Stream")], "data: private").into_response();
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

    async fn guardrail(&self, name: &str, spec: Value) {
        self.create(
            "/admin/v1/resources/guardrail",
            json!({ "name": name, "spec": spec }),
        )
        .await;
    }

    async fn model(&self, name: &str, guardrails: &[&str]) {
        self.create(
            "/admin/v1/resources/model",
            json!({
                "name": name,
                "spec": {
                    "provider_key": "pk",
                    "upstream_model": "up-alpha",
                    "guardrails": guardrails,
                },
            }),
        )
        .await;
    }

    async fn caller_key(&self, allowed: &[&str]) -> String {
        let (status, json) = self
            .admin(
                reqwest::Method::POST,
                "/admin/v1/api-keys",
                json!({ "name": "dev", "allowed_models": allowed }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{json}");
        json["key"].as_str().expect("plaintext key").to_string()
    }

    async fn reload(&self) {
        poll_once(&self.state).await;
    }

    async fn chat(&self, key: &str, model: &str, text: &str) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("{}/v1/chat/completions", self.proxy))
            .bearer_auth(key)
            .json(&json!({
                "model": model,
                "messages": [{ "role": "user", "content": text }],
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
}

#[tokio::test]
async fn a_blocked_input_never_reaches_the_upstream() {
    let fx = fixture("fine").await;
    fx.guardrail(
        "secrets",
        json!({
            "input": [{ "name": "password", "matcher": "keyword", "pattern": "hunter2", "action": "block" }],
        }),
    )
    .await;
    fx.model("alpha", &["secrets"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "my password is HUNTER2").await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "guardrail_blocked");
    assert_eq!(fx.upstream.count(), 0, "the upstream never saw it");

    let events = fx.usage_events().await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["status"], "403");
}

#[tokio::test]
async fn a_redacted_input_is_what_the_upstream_sees() {
    let fx = fixture("fine").await;
    fx.guardrail(
        "pii",
        json!({ "input": [{ "name": "email", "matcher": "email", "action": "redact" }] }),
    )
    .await;
    fx.model("alpha", &["pii"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "write to me@example.com").await;
    assert_eq!(response.status(), StatusCode::OK);

    let sent = fx.upstream.bodies();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["messages"][0]["content"], "write to [redacted]");
}

#[tokio::test]
async fn monitor_mode_reports_and_changes_nothing() {
    let fx = fixture("fine").await;
    fx.guardrail(
        "watch",
        json!({
            "mode": "monitor",
            "input": [{ "name": "password", "matcher": "keyword", "pattern": "hunter2", "action": "block" }],
        }),
    )
    .await;
    fx.model("alpha", &["watch"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "my password is hunter2").await;
    assert_eq!(response.status(), StatusCode::OK);

    let sent = fx.upstream.bodies();
    assert_eq!(sent[0]["messages"][0]["content"], "my password is hunter2");
}

#[tokio::test]
async fn an_output_rule_refuses_the_answer() {
    let fx = fixture("here is the key sk-abc123").await;
    fx.guardrail(
        "leaks",
        json!({
            "output": [{ "name": "key", "matcher": "regex", "pattern": "sk-[a-z0-9]+", "action": "block" }],
        }),
    )
    .await;
    fx.model("alpha", &["leaks"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "hello").await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(fx.upstream.count(), 1, "the upstream was called once");
}

#[tokio::test]
async fn an_output_redaction_rewrites_the_answer() {
    let fx = fixture("write to me@example.com").await;
    fx.guardrail(
        "pii",
        json!({ "output": [{ "name": "email", "matcher": "email", "action": "redact" }] }),
    )
    .await;
    fx.model("alpha", &["pii"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("json");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "write to [redacted]"
    );
}

#[tokio::test]
async fn a_pattern_that_does_not_compile_is_refused_at_write_time() {
    let fx = fixture("fine").await;
    let (status, json) = fx
        .admin(
            reqwest::Method::POST,
            "/admin/v1/resources/guardrail",
            json!({
                "name": "broken",
                "spec": {
                    "input": [{ "name": "bad", "matcher": "regex", "pattern": "(", "action": "block" }],
                },
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
}

#[tokio::test]
async fn a_model_cannot_name_a_guardrail_that_does_not_exist() {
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
                    "guardrails": ["missing"],
                },
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
}

#[tokio::test]
async fn missing_plugin_disables_the_protected_model_until_restored() {
    use kalgateway_core::ResourceKind;
    let fx = fixture("fine").await;
    let plugin = json!({"engine":"llm_guard","url":"http://127.0.0.1:8000"});
    fx.create(
        "/admin/v1/resources/guardrail_plugin",
        json!({"name":"scanner","spec":plugin}),
    )
    .await;
    fx.guardrail("required", json!({"plugins":["scanner"]}))
        .await;
    fx.model("protected", &["required"]).await;
    fx.model("other", &[]).await;
    let key = fx.caller_key(&["*"]).await;
    let (status, _) = fx
        .admin(
            reqwest::Method::DELETE,
            "/admin/v1/resources/guardrail/required",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Simulate a broken reference introduced outside the control API.
    fx.state
        .store
        .delete_resource(ResourceKind::GuardrailPlugin, "scanner", "test")
        .await
        .unwrap();
    fx.reload().await;
    assert_eq!(
        fx.chat(&key, "protected", "hello").await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(fx.upstream.count(), 0);
    assert!(fx.state.runtime.load().resolve("other").is_some());
    assert!(fx
        .state
        .runtime
        .load()
        .warnings
        .iter()
        .any(|w| w.contains("scanner")));
    fx.state
        .store
        .upsert_resource(ResourceKind::GuardrailPlugin, "scanner", plugin, "test")
        .await
        .unwrap();
    fx.reload().await;
    assert!(fx.state.runtime.load().resolve("protected").is_some());
}

#[tokio::test]
async fn guarded_streams_fail_closed_even_if_the_provider_changes_the_response_type() {
    let fx = fixture("unexpected-stream").await;
    fx.guardrail(
        "leaks",
        json!({"output":[{"name":"email","matcher":"email","action":"redact"}]}),
    )
    .await;
    fx.model("alpha", &["leaks"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;
    let response = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", fx.proxy))
        .bearer_auth(&key)
        .json(&json!({"model":"alpha","messages":[],"stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        "stream_requires_buffering"
    );
    assert_eq!(fx.upstream.count(), 0);
    let r = fx.chat(&key, "alpha", "hello").await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert!(!r.text().await.unwrap().contains("private"));
    assert_eq!(fx.upstream.count(), 1);
}
