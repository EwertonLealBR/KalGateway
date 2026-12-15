//! End to end: routing models, limits and usage events.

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

#[derive(Clone, Default)]
struct Recorder {
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Recorder {
    fn push(&self, body: Value) {
        self.seen.lock().expect("lock").push(body);
    }

    fn count(&self) -> usize {
        self.seen.lock().expect("lock").len()
    }

    fn bodies(&self) -> Vec<Value> {
        self.seen.lock().expect("lock").clone()
    }
}

#[derive(Clone, Copy)]
enum Behavior {
    Ok,
    ServerError,
    RateLimited,
    BadRequest,
}

#[derive(Clone)]
struct Fake {
    behavior: Behavior,
    recorder: Recorder,
}

/// An OpenAI chunk stream that reports usage on its last chunk.
const STREAM: &str = concat!(
    r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"hi"}}]}"#,
    "\n\n",
    r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#,
    "\n\n",
    "data: [DONE]",
    "\n\n",
);

async fn fake_chat(State(fake): State<Fake>, Json(body): Json<Value>) -> Response {
    fake.recorder.push(body.clone());

    match fake.behavior {
        Behavior::Ok => {
            if body["stream"].as_bool().unwrap_or(false) {
                ([(header::CONTENT_TYPE, "text/event-stream")], STREAM).into_response()
            } else {
                Json(json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "model": body["model"],
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "hi" },
                        "finish_reason": "stop",
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 },
                }))
                .into_response()
            }
        }
        Behavior::ServerError => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": { "message": "boom", "type": "server_error" } })),
        )
            .into_response(),
        Behavior::RateLimited => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": { "message": "slow down", "type": "rate_limit_error" } })),
        )
            .into_response(),
        Behavior::BadRequest => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": { "message": "nope", "type": "invalid_request_error" } })),
        )
            .into_response(),
    }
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
    store: Arc<dyn KalStore>,
    usage: Arc<UsageRecorder>,
    /// Held so the temporary directory outlives every test that uses the store.
    _dir: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("kalgateway.db");
    let store = LibsqlStore::open(&StoreTarget::Local {
        path: path.to_string_lossy().into_owned(),
    })
    .await
    .expect("open store");
    store.migrate().await.expect("migrate");
    let store: Arc<dyn KalStore> = Arc::new(store);

    let usage = UsageRecorder::spawn(store.clone(), 50, Duration::from_secs(60));
    let state = Arc::new(
        AppState::new(
            store.clone(),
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
    Fixture {
        proxy,
        control,
        state,
        store,
        usage,
        _dir: dir,
    }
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

    /// A provider key and a model of the same name, backed by a fake upstream.
    async fn provider(&self, name: &str, behavior: Behavior) -> Recorder {
        let recorder = Recorder::default();
        let url = serve(
            Router::new()
                .route("/v1/chat/completions", post(fake_chat))
                .with_state(Fake {
                    behavior,
                    recorder: recorder.clone(),
                }),
        )
        .await;

        self.create(
            "/admin/v1/provider-keys",
            json!({
                "name": format!("pk-{name}"),
                "provider": "openai_compatible",
                "base_url": format!("{url}/v1"),
                "api_key": "sk-upstream",
            }),
        )
        .await;
        self.create(
            "/admin/v1/resources/model",
            json!({
                "name": name,
                "spec": { "provider_key": format!("pk-{name}"), "upstream_model": format!("up-{name}") },
            }),
        )
        .await;
        recorder
    }

    async fn route(&self, name: &str, spec: Value) {
        self.create(
            "/admin/v1/resources/routing_model",
            json!({ "name": name, "spec": spec }),
        )
        .await;
    }

    async fn limit_policy(&self, name: &str, spec: Value) {
        self.create(
            "/admin/v1/resources/limit_policy",
            json!({ "name": name, "spec": spec }),
        )
        .await;
    }

    async fn caller_key(&self, allowed: &[&str], limit_policy: Option<&str>) -> String {
        let (status, json) = self
            .admin(
                reqwest::Method::POST,
                "/admin/v1/api-keys",
                json!({
                    "name": "dev",
                    "allowed_models": allowed,
                    "limit_policy": limit_policy,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{json}");
        json["key"].as_str().expect("plaintext key").to_string()
    }

    async fn reload(&self) {
        poll_once(&self.state).await;
    }

    async fn chat(&self, key: &str, model: &str) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("{}/v1/chat/completions", self.proxy))
            .bearer_auth(key)
            .json(&json!({
                "model": model,
                "messages": [{ "role": "user", "content": "hello" }],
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

// ---------------------------------------------------------------- routing

#[tokio::test]
async fn a_route_sends_to_its_first_target() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::Ok).await;
    let beta = fx.provider("beta", Behavior::Ok).await;
    fx.route(
        "chat",
        json!({ "targets": [{ "model": "alpha" }, { "model": "beta" }] }),
    )
    .await;
    let key = fx.caller_key(&["chat"], None).await;
    fx.reload().await;

    let response = fx.chat(&key, "chat").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(alpha.count(), 1);
    assert_eq!(beta.count(), 0, "the second target is failover only");
    assert_eq!(alpha.bodies()[0]["model"], "up-alpha");
}

#[tokio::test]
async fn a_failing_target_fails_over_and_then_stays_out_of_the_way() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::ServerError).await;
    let beta = fx.provider("beta", Behavior::Ok).await;
    fx.route(
        "chat",
        json!({ "targets": [{ "model": "alpha" }, { "model": "beta" }], "retries": 1 }),
    )
    .await;
    let key = fx.caller_key(&["chat"], None).await;
    fx.reload().await;

    let first = fx.chat(&key, "chat").await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(alpha.count(), 1);
    assert_eq!(beta.count(), 1, "the retry went to the second target");

    let second = fx.chat(&key, "chat").await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(alpha.count(), 1, "a cooling target is skipped");
    assert_eq!(beta.count(), 2);
}

#[tokio::test]
async fn a_rate_limited_target_also_fails_over() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::RateLimited).await;
    let beta = fx.provider("beta", Behavior::Ok).await;
    fx.route(
        "chat",
        json!({ "targets": [{ "model": "alpha" }, { "model": "beta" }] }),
    )
    .await;
    let key = fx.caller_key(&["chat"], None).await;
    fx.reload().await;

    let response = fx.chat(&key, "chat").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(alpha.count(), 1);
    assert_eq!(beta.count(), 1);
}

#[tokio::test]
async fn a_client_error_is_answered_without_a_retry() {
    let fx = fixture().await;
    fx.provider("alpha", Behavior::BadRequest).await;
    let beta = fx.provider("beta", Behavior::Ok).await;
    fx.route(
        "chat",
        json!({ "targets": [{ "model": "alpha" }, { "model": "beta" }] }),
    )
    .await;
    let key = fx.caller_key(&["chat"], None).await;
    fx.reload().await;

    let response = fx.chat(&key, "chat").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        beta.count(),
        0,
        "another target would not fix a bad request"
    );
}

#[tokio::test]
async fn weights_decide_the_split() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::Ok).await;
    let beta = fx.provider("beta", Behavior::Ok).await;
    fx.route(
        "chat",
        json!({
            "strategy": "weighted_round_robin",
            "targets": [{ "model": "alpha", "weight": 3 }, { "model": "beta", "weight": 1 }],
        }),
    )
    .await;
    let key = fx.caller_key(&["chat"], None).await;
    fx.reload().await;

    for _ in 0..4 {
        assert_eq!(fx.chat(&key, "chat").await.status(), StatusCode::OK);
    }
    assert_eq!(alpha.count(), 3);
    assert_eq!(beta.count(), 1);
}

#[tokio::test]
async fn routes_are_listed_with_the_models() {
    let fx = fixture().await;
    fx.provider("alpha", Behavior::Ok).await;
    fx.route("chat", json!({ "targets": [{ "model": "alpha" }] }))
        .await;
    let key = fx.caller_key(&["chat"], None).await;
    fx.reload().await;

    let response = reqwest::Client::new()
        .get(format!("{}/v1/models", fx.proxy))
        .bearer_auth(&key)
        .send()
        .await
        .expect("models request");
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["data"][0]["id"], "chat");
    assert_eq!(body["data"][0]["owned_by"], "kalgateway");
}

#[tokio::test]
async fn a_route_to_an_unknown_model_is_rejected() {
    let fx = fixture().await;
    fx.provider("alpha", Behavior::Ok).await;

    let (status, json) = fx
        .admin(
            reqwest::Method::POST,
            "/admin/v1/resources/routing_model",
            json!({ "name": "chat", "spec": { "targets": [{ "model": "ghost" }] } }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    assert!(
        json["error"]["message"]
            .as_str()
            .expect("message")
            .contains("ghost"),
        "{json}"
    );
}

// ----------------------------------------------------------------- limits

#[tokio::test]
async fn a_request_limit_refuses_calls_past_the_minute() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::Ok).await;
    fx.limit_policy("small", json!({ "requests_per_minute": 2 }))
        .await;
    let key = fx.caller_key(&["alpha"], Some("small")).await;
    fx.reload().await;

    assert_eq!(fx.chat(&key, "alpha").await.status(), StatusCode::OK);
    assert_eq!(fx.chat(&key, "alpha").await.status(), StatusCode::OK);

    let refused = fx.chat(&key, "alpha").await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        refused
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .is_some(),
        "the client is told when to come back"
    );
    let body: Value = refused.json().await.expect("json");
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert_eq!(
        alpha.count(),
        2,
        "a refused call never reaches the upstream"
    );
}

#[tokio::test]
async fn a_token_limit_refuses_calls_once_the_budget_is_spent() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::Ok).await;
    fx.limit_policy("tiny", json!({ "tokens_per_minute": 10 }))
        .await;
    let key = fx.caller_key(&["alpha"], Some("tiny")).await;
    fx.reload().await;

    // The first call reports 15 tokens, which already exceeds the budget.
    assert_eq!(fx.chat(&key, "alpha").await.status(), StatusCode::OK);
    let refused = fx.chat(&key, "alpha").await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let body: Value = refused.json().await.expect("json");
    assert!(
        body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("token"),
        "{body}"
    );
    assert_eq!(alpha.count(), 1);
}

#[tokio::test]
async fn limits_belong_to_the_key_that_carries_them() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::Ok).await;
    fx.limit_policy("one", json!({ "requests_per_minute": 1 }))
        .await;
    let limited = fx.caller_key(&["alpha"], Some("one")).await;
    let free = fx.caller_key(&["alpha"], None).await;
    fx.reload().await;

    assert_eq!(fx.chat(&limited, "alpha").await.status(), StatusCode::OK);
    assert_eq!(
        fx.chat(&limited, "alpha").await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        fx.chat(&free, "alpha").await.status(),
        StatusCode::OK,
        "a key without a policy is not limited"
    );
    assert_eq!(alpha.count(), 2);
}

#[tokio::test]
async fn limit_errors_use_the_anthropic_shape_on_messages() {
    let fx = fixture().await;
    fx.provider("alpha", Behavior::Ok).await;
    fx.limit_policy("one", json!({ "requests_per_minute": 1 }))
        .await;
    let key = fx.caller_key(&["alpha"], Some("one")).await;
    fx.reload().await;

    let client = reqwest::Client::new();
    let send = || async {
        client
            .post(format!("{}/v1/messages", fx.proxy))
            .header("x-api-key", &key)
            .json(&json!({
                "model": "alpha",
                "max_tokens": 16,
                "messages": [{ "role": "user", "content": "hello" }],
            }))
            .send()
            .await
            .expect("messages request")
    };

    assert_eq!(send().await.status(), StatusCode::OK);
    let refused = send().await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let body: Value = refused.json().await.expect("json");
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "rate_limit_error");
}

// ------------------------------------------------------------------ usage

#[tokio::test]
async fn a_completed_call_is_recorded_with_tokens_and_cost() {
    let fx = fixture().await;
    fx.provider("alpha", Behavior::Ok).await;
    let (status, _) = fx
        .admin(
            reqwest::Method::PUT,
            "/admin/v1/resources/model/alpha",
            json!({
                "spec": {
                    "provider_key": "pk-alpha",
                    "upstream_model": "up-alpha",
                    "pricing": { "input_micros_per_1k": 1000, "output_micros_per_1k": 2000 },
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let key = fx.caller_key(&["alpha"], None).await;
    fx.reload().await;

    assert_eq!(fx.chat(&key, "alpha").await.status(), StatusCode::OK);

    let events = fx.usage_events().await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event["model"], "alpha");
    assert_eq!(event["provider"], "openai_compatible");
    assert_eq!(event["upstream_model"], "up-alpha");
    assert_eq!(event["input_tokens"], 10);
    assert_eq!(event["output_tokens"], 5);
    assert_eq!(event["status"], "200");
    assert_eq!(
        event["cost_micros"], 20,
        "10 input at 1000 per 1k plus 5 output at 2000 per 1k"
    );
    assert!(event["api_key_id"].is_string());
    assert!(event["latency_ms"].is_number());
}

#[tokio::test]
async fn a_streamed_call_is_recorded_when_the_stream_ends() {
    let fx = fixture().await;
    fx.provider("alpha", Behavior::Ok).await;
    let key = fx.caller_key(&["alpha"], None).await;
    fx.reload().await;

    let response = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", fx.proxy))
        .bearer_auth(&key)
        .json(&json!({
            "model": "alpha",
            "stream": true,
            "messages": [{ "role": "user", "content": "hello" }],
        }))
        .send()
        .await
        .expect("chat request");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await.expect("stream body");
    assert!(body.contains("data: [DONE]"), "{body}");

    let events = fx.usage_events().await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["input_tokens"], 10);
    assert_eq!(events[0]["output_tokens"], 5);
    assert_eq!(events[0]["status"], "200");
}

#[tokio::test]
async fn a_failed_call_is_recorded_with_its_status() {
    let fx = fixture().await;
    fx.provider("alpha", Behavior::ServerError).await;
    let key = fx.caller_key(&["alpha"], None).await;
    fx.reload().await;

    assert_eq!(
        fx.chat(&key, "alpha").await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );

    let events = fx.usage_events().await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["status"], "500");
    assert!(events[0]["input_tokens"].is_null(), "no usage was reported");
}

#[tokio::test]
async fn usage_writes_do_not_move_the_configuration_revision() {
    let fx = fixture().await;
    fx.provider("alpha", Behavior::Ok).await;
    let key = fx.caller_key(&["alpha"], None).await;
    fx.reload().await;

    let before = fx.store.revision().await.expect("revision");
    assert_eq!(fx.chat(&key, "alpha").await.status(), StatusCode::OK);
    let events = fx.usage_events().await;
    assert_eq!(events.len(), 1);

    let after = fx.store.revision().await.expect("revision");
    assert_eq!(after, before, "usage is not configuration");
}

#[tokio::test]
async fn a_missing_limit_policy_never_grants_unlimited_access() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::Ok).await;
    fx.limit_policy("device", json!({"requests_per_minute":1}))
        .await;
    let key = fx.caller_key(&["alpha"], Some("device")).await;
    let (status, _) = fx
        .admin(
            reqwest::Method::DELETE,
            "/admin/v1/resources/limit_policy/device",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    fx.state
        .store
        .delete_resource(kalgateway_core::ResourceKind::LimitPolicy, "device", "test")
        .await
        .unwrap();
    fx.reload().await;
    assert_eq!(
        fx.chat(&key, "alpha").await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(alpha.count(), 0);
    fx.limit_policy("device", json!({"requests_per_minute":1}))
        .await;
    fx.reload().await;
    assert_eq!(fx.chat(&key, "alpha").await.status(), StatusCode::OK);
    assert_eq!(
        fx.chat(&key, "alpha").await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn adaptive_routes_use_pricing_health_response_time_and_target_weight() {
    let fx = fixture().await;
    let alpha = fx.provider("alpha", Behavior::Ok).await;
    let beta = fx.provider("beta", Behavior::Ok).await;
    let failing = fx.provider("failing", Behavior::ServerError).await;
    for (model, rate) in [("alpha", 10), ("beta", 2)] {
        fx.create("/admin/v1/resources/model",json!({
            "name":model,"spec":{"provider_key":format!("pk-{model}"),"upstream_model":format!("up-{model}"),
            "pricing":{"input_micros_per_1k":rate,"output_micros_per_1k":rate}}
        })).await;
    }
    for strategy in ["cost", "capacity", "latency", "health"] {
        let first = if strategy == "health" {
            "failing"
        } else {
            "alpha"
        };
        fx.route(
            strategy,
            json!({"strategy":strategy,"cooldown_ms":0,
            "targets":[{"model":first},{"model":"beta","weight":2}]}),
        )
        .await;
    }
    let key = fx
        .caller_key(&["cost", "capacity", "latency", "health"], None)
        .await;
    fx.reload().await;
    for strategy in ["cost", "capacity"] {
        assert_eq!(fx.chat(&key, strategy).await.status(), StatusCode::OK);
    }
    assert_eq!((alpha.count(), beta.count()), (0, 2));
    for strategy in ["latency", "latency", "health", "health"] {
        assert_eq!(fx.chat(&key, strategy).await.status(), StatusCode::OK);
    }
    assert_eq!((alpha.count(), beta.count(), failing.count()), (1, 5, 1));
}
