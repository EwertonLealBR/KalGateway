//! End to end: guardrail plugins, engines that run outside the gateway.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use kalgateway_core::SnapshotHandle;
use kalgateway_crypto::MasterKey;
use kalgateway_obs::Metrics;
use kalgateway_runtime::RuntimeHandle;
use kalgateway_server::app::{control_router, metrics_router, proxy_router, AppState, SharedState};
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

/// What a stand-in engine answers on one path.
#[derive(Clone)]
enum Reply {
    /// A fixed answer.
    Json(Value),
    /// LLM Guard leaving the prompt alone.
    EchoPrompt,
    /// LLM Guard leaving the output alone.
    EchoOutput,
}

/// An LLM Guard answer about a prompt.
fn prompt_reply(sanitized: &str, is_valid: bool, scanners: Value) -> Reply {
    Reply::Json(json!({
        "sanitized_prompt": sanitized,
        "is_valid": is_valid,
        "scanners": scanners,
    }))
}

/// An LLM Guard answer about an output.
fn output_reply(sanitized: &str, is_valid: bool, scanners: Value) -> Reply {
    Reply::Json(json!({
        "sanitized_output": sanitized,
        "is_valid": is_valid,
        "scanners": scanners,
    }))
}

/// A stand-in engine: one reply per path, and a record of what it was sent.
#[derive(Clone)]
struct Engine {
    seen: Arc<Mutex<Vec<(String, Value)>>>,
    replies: Arc<HashMap<String, Reply>>,
}

impl Engine {
    fn seen(&self) -> Vec<(String, Value)> {
        self.seen.lock().expect("lock").clone()
    }

    /// How many times one path was called.
    fn calls(&self, path: &str) -> usize {
        self.seen().iter().filter(|(seen, _)| seen == path).count()
    }
}

async fn engine_handle(
    State(engine): State<Engine>,
    uri: Uri,
    Json(body): Json<Value>,
) -> Response {
    let path = uri.path().to_string();
    let reply = match engine.replies.get(&path) {
        Some(Reply::Json(value)) => value.clone(),
        Some(Reply::EchoPrompt) => json!({
            "sanitized_prompt": body["prompt"],
            "is_valid": true,
            "scanners": {},
        }),
        Some(Reply::EchoOutput) => json!({
            "sanitized_output": body["output"],
            "is_valid": true,
            "scanners": {},
        }),
        None => {
            engine.seen.lock().expect("lock").push((path, body));
            return (StatusCode::NOT_FOUND, "no reply for this path").into_response();
        }
    };
    engine.seen.lock().expect("lock").push((path, body));
    Json(reply).into_response()
}

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    format!("http://{addr}")
}

async fn serve_engine(replies: Vec<(&str, Reply)>) -> (String, Engine) {
    let engine = Engine {
        seen: Arc::new(Mutex::new(Vec::new())),
        replies: Arc::new(
            replies
                .into_iter()
                .map(|(path, reply)| (path.to_string(), reply))
                .collect(),
        ),
    };
    let router = Router::new()
        .fallback(engine_handle)
        .with_state(engine.clone());
    (serve(router).await, engine)
}

/// A URL nothing is listening on.
async fn dead_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{addr}")
}

struct Fixture {
    proxy: String,
    control: String,
    metrics: String,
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
    let metrics = serve(metrics_router(state.clone())).await;

    let fixture = Fixture {
        proxy,
        control,
        metrics,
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

    async fn plugin(&self, name: &str, spec: Value) {
        self.create(
            "/admin/v1/resources/guardrail_plugin",
            json!({ "name": name, "spec": spec }),
        )
        .await;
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

    async fn metrics(&self) -> String {
        reqwest::Client::new()
            .get(format!("{}/metrics", self.metrics))
            .send()
            .await
            .expect("metrics request")
            .text()
            .await
            .expect("metrics text")
    }
}

#[tokio::test]
async fn an_engine_that_refuses_the_input_stops_the_call() {
    let fx = fixture("fine").await;
    let (url, engine) = serve_engine(vec![(
        "/analyze/prompt",
        prompt_reply(
            "my password is hunter2",
            false,
            json!({ "PromptInjection": 0.99 }),
        ),
    )])
    .await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail("safety", json!({ "plugins": ["llm-guard"] }))
        .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "my password is hunter2").await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "guardrail_blocked");
    assert!(
        body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("llm-guard"),
        "{body}"
    );
    assert_eq!(fx.upstream.count(), 0, "the upstream never saw it");

    let events = fx.usage_events().await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["status"], "403");
    assert_eq!(engine.calls("/analyze/prompt"), 1);
}

#[tokio::test]
async fn an_engine_that_rewrites_the_input_is_what_the_upstream_sees() {
    let fx = fixture("fine").await;
    let (url, _engine) = serve_engine(vec![
        (
            "/analyze/prompt",
            prompt_reply("my name is [REDACTED]", true, json!({ "Anonymize": 1.0 })),
        ),
        ("/analyze/output", Reply::EchoOutput),
    ])
    .await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail("safety", json!({ "plugins": ["llm-guard"] }))
        .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "my name is Ada").await;
    assert_eq!(response.status(), StatusCode::OK);
    let sent = fx.upstream.bodies();
    assert_eq!(sent[0]["messages"][0]["content"], "my name is [REDACTED]");
}

#[tokio::test]
async fn an_engine_that_refuses_the_output_refuses_the_answer() {
    let fx = fixture("here is the key sk-abc123").await;
    let (url, engine) = serve_engine(vec![
        ("/analyze/prompt", Reply::EchoPrompt),
        (
            "/analyze/output",
            output_reply(
                "here is the key sk-abc123",
                false,
                json!({ "Sensitive": 0.91 }),
            ),
        ),
    ])
    .await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail("safety", json!({ "plugins": ["llm-guard"] }))
        .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "what is the key").await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(fx.upstream.count(), 1, "the upstream was called once");

    let seen = engine.seen();
    let output = seen
        .iter()
        .find(|(path, _)| path == "/analyze/output")
        .expect("the output was checked");
    assert_eq!(output.1["prompt"], "what is the key");
    assert_eq!(output.1["output"], "here is the key sk-abc123");
}

#[tokio::test]
async fn an_engine_that_rewrites_the_output_is_what_the_client_sees() {
    let fx = fixture("write to me@example.com").await;
    let (url, _engine) = serve_engine(vec![
        ("/analyze/prompt", Reply::EchoPrompt),
        (
            "/analyze/output",
            output_reply("write to [REDACTED]", true, json!({ "Anonymize": 1.0 })),
        ),
    ])
    .await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail("safety", json!({ "plugins": ["llm-guard"] }))
        .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("json");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "write to [REDACTED]"
    );
}

#[tokio::test]
async fn an_engine_that_is_down_refuses_the_call_by_default() {
    let fx = fixture("fine").await;
    let url = dead_url().await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail("safety", json!({ "plugins": ["llm-guard"] }))
        .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "hello").await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(fx.upstream.count(), 0);
}

#[tokio::test]
async fn an_engine_that_is_down_can_be_told_to_let_calls_through() {
    let fx = fixture("fine").await;
    let url = dead_url().await;
    fx.plugin(
        "llm-guard",
        json!({
            "engine": "llm_guard",
            "url": url,
            "on_error": "allow",
        }),
    )
    .await;
    fx.guardrail("safety", json!({ "plugins": ["llm-guard"] }))
        .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(fx.upstream.count(), 1);
}

#[tokio::test]
async fn monitor_mode_asks_the_engine_and_changes_nothing() {
    let fx = fixture("fine").await;
    let (url, engine) = serve_engine(vec![
        (
            "/analyze/prompt",
            prompt_reply(
                "my password is hunter2",
                false,
                json!({ "PromptInjection": 0.99 }),
            ),
        ),
        ("/analyze/output", Reply::EchoOutput),
    ])
    .await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail(
        "safety",
        json!({ "mode": "monitor", "plugins": ["llm-guard"] }),
    )
    .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "my password is hunter2").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        engine.calls("/analyze/prompt"),
        1,
        "the engine was still asked"
    );
    let sent = fx.upstream.bodies();
    assert_eq!(sent[0]["messages"][0]["content"], "my password is hunter2");
}

#[tokio::test]
async fn the_rules_run_before_the_engine() {
    let fx = fixture("fine").await;
    let (url, engine) = serve_engine(vec![
        ("/analyze/prompt", Reply::EchoPrompt),
        ("/analyze/output", Reply::EchoOutput),
    ])
    .await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail(
        "safety",
        json!({
            "input": [{ "name": "email", "matcher": "email", "action": "redact" }],
            "plugins": ["llm-guard"],
        }),
    )
    .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "write to me@example.com").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(engine.seen()[0].1["prompt"], "write to [redacted]");
}

#[tokio::test]
async fn a_guardrail_cannot_name_a_plugin_that_does_not_exist() {
    let fx = fixture("fine").await;
    let (status, json) = fx
        .admin(
            reqwest::Method::POST,
            "/admin/v1/resources/guardrail",
            json!({ "name": "safety", "spec": { "plugins": ["missing"] } }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
}

#[tokio::test]
async fn a_plugin_the_gateway_cannot_use_is_refused() {
    let fx = fixture("fine").await;
    let (status, json) = fx
        .admin(
            reqwest::Method::POST,
            "/admin/v1/resources/guardrail_plugin",
            json!({ "name": "broken", "spec": { "engine": "llm_guard", "url": "not-a-url" } }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
}

#[tokio::test]
async fn a_plugin_a_guardrail_names_cannot_be_deleted() {
    let fx = fixture("fine").await;
    let (url, _engine) = serve_engine(vec![("/analyze/prompt", Reply::EchoPrompt)]).await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail("safety", json!({ "plugins": ["llm-guard"] }))
        .await;

    let (status, json) = fx
        .admin(
            reqwest::Method::DELETE,
            "/admin/v1/resources/guardrail_plugin/llm-guard",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");

    let (status, _json) = fx
        .admin(
            reqwest::Method::DELETE,
            "/admin/v1/resources/guardrail/safety",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _json) = fx
        .admin(
            reqwest::Method::DELETE,
            "/admin/v1/resources/guardrail_plugin/llm-guard",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "nothing names it any more");
}

#[tokio::test]
async fn plugin_calls_are_counted() {
    let fx = fixture("fine").await;
    let (url, _engine) = serve_engine(vec![
        ("/analyze/prompt", Reply::EchoPrompt),
        ("/analyze/output", Reply::EchoOutput),
    ])
    .await;
    fx.plugin("llm-guard", json!({ "engine": "llm_guard", "url": url }))
        .await;
    fx.guardrail("safety", json!({ "plugins": ["llm-guard"] }))
        .await;
    fx.model("alpha", &["safety"]).await;
    let key = fx.caller_key(&["alpha"]).await;
    fx.reload().await;

    let response = fx.chat(&key, "alpha", "hello").await;
    assert_eq!(response.status(), StatusCode::OK);

    let metrics = fx.metrics().await;
    assert!(
        metrics.contains("kalgateway_guardrail_plugin_calls_total"),
        "{metrics}"
    );
    assert!(
        metrics.contains("policy=\"safety\"") && metrics.contains("outcome=\"clean\""),
        "{metrics}"
    );
}
