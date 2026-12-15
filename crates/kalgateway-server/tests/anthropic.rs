//! End to end: Anthropic on both sides of the gateway.
//!
//! Outbound: an OpenAI-shaped client in front of an Anthropic upstream.
//! Inbound: an Anthropic-shaped client in front of an OpenAI-compatible
//! upstream, and in front of an Anthropic upstream, where nothing is
//! translated at all.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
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
use serde_json::{json, Value};
use tokio::net::TcpListener;

const MASTER: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const ADMIN_TOKEN: &str = "admin-test-token";
const UPSTREAM_SECRET: &str = "sk-upstream-secret";
const ALIAS: &str = "claude-alias";

/// Which canned Messages API reply the fake Anthropic upstream returns.
#[derive(Clone, Copy)]
enum Mode {
    Text,
    Tools,
    Error,
}

#[derive(Clone)]
struct Seen {
    api_key: Option<String>,
    version: Option<String>,
    authorization: Option<String>,
    body: Value,
}

#[derive(Clone, Default)]
struct Recorder {
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Recorder {
    fn calls(&self) -> Vec<Seen> {
        self.seen.lock().expect("lock").clone()
    }

    fn record(&self, headers: &HeaderMap, body: &Value) {
        self.seen.lock().expect("lock").push(Seen {
            api_key: header_text(headers, "x-api-key"),
            version: header_text(headers, "anthropic-version"),
            authorization: header_text(headers, "authorization"),
            body: body.clone(),
        });
    }
}

#[derive(Clone)]
struct Upstream {
    mode: Mode,
    recorder: Recorder,
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// A complete Anthropic text stream, in the documented event order.
const TEXT_STREAM: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":7}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#,
    "\n\n",
    "event: content_block_stop\n",
    r#"data: {"type":"content_block_stop","index":0}"#,
    "\n\n",
    "event: message_delta\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
    "\n\n",
    "event: message_stop\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);

/// An OpenAI chunk stream, with usage on the final chunk.
const OPENAI_STREAM: &str = concat!(
    r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}"#,
    "\n\n",
    r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Hi"}}]}"#,
    "\n\n",
    r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}}"#,
    "\n\n",
    "data: [DONE]",
    "\n\n",
);

async fn fake_messages(
    State(upstream): State<Upstream>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    upstream.recorder.record(&headers, &body);

    match upstream.mode {
        Mode::Error => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "type": "error",
                "error": { "type": "invalid_request_error", "message": "bad model" },
            })),
        )
            .into_response(),
        Mode::Tools => Json(json!({
            "id": "msg_tools",
            "type": "message",
            "role": "assistant",
            "content": [
                { "type": "text", "text": "Checking." },
                {
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "get_weather",
                    "input": { "location": "Paris" },
                },
            ],
            "stop_reason": "tool_use",
            "usage": { "input_tokens": 9, "output_tokens": 5 },
        }))
        .into_response(),
        Mode::Text => {
            if body["stream"].as_bool().unwrap_or(false) {
                ([(header::CONTENT_TYPE, "text/event-stream")], TEXT_STREAM).into_response()
            } else {
                Json(json!({
                    "id": "msg_1",
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "text", "text": "Hello there" }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 8, "output_tokens": 4 },
                }))
                .into_response()
            }
        }
    }
}

async fn fake_openai_chat(
    State(recorder): State<Recorder>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    recorder.record(&headers, &body);

    if body["stream"].as_bool().unwrap_or(false) {
        ([(header::CONTENT_TYPE, "text/event-stream")], OPENAI_STREAM).into_response()
    } else {
        Json(json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "created": 1,
            "model": body["model"],
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "Hello there" },
                "finish_reason": "stop",
            }],
            "usage": { "prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12 },
        }))
        .into_response()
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

struct Harness {
    proxy: String,
    control: String,
    state: SharedState,
    recorder: Recorder,
    caller_key: String,
}

async fn admin_post(client: &reqwest::Client, harness: &Harness, path: &str, body: Value) -> Value {
    let response = client
        .post(format!("{}{path}", harness.control))
        .bearer_auth(ADMIN_TOKEN)
        .json(&body)
        .send()
        .await
        .expect("admin request");
    assert_eq!(response.status(), StatusCode::CREATED, "{path}");
    response.json().await.expect("admin json")
}

/// Boot a gateway against a temporary store and a fake upstream, then provision
/// one provider key, one model alias and one caller key.
async fn boot(
    make_router: impl FnOnce(Recorder) -> Router,
    provider: &str,
    upstream_model: &str,
) -> Harness {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("kalgateway.db");
    let store = LibsqlStore::open(&StoreTarget::Local {
        path: path.to_string_lossy().into_owned(),
    })
    .await
    .expect("open store");
    store.migrate().await.expect("migrate");
    let store: Arc<dyn KalStore> = Arc::new(store);

    let recorder = Recorder::default();
    let upstream_url = serve(make_router(recorder.clone())).await;

    let state = Arc::new(AppState::new(
        store,
        SnapshotHandle::default(),
        RuntimeHandle::default(),
        Arc::new(Metrics::new("test")),
        Some(MasterKey::from_hex(MASTER).expect("master key")),
    ));
    poll_once(&state).await;

    let proxy = serve(proxy_router(state.clone())).await;
    let control = serve(control_router(state.clone(), ADMIN_TOKEN.to_string())).await;
    let harness = Harness {
        proxy,
        control,
        state,
        recorder,
        caller_key: String::new(),
    };

    let client = reqwest::Client::new();
    admin_post(
        &client,
        &harness,
        "/admin/v1/provider-keys",
        json!({
            "name": "main",
            "provider": provider,
            "base_url": format!("{upstream_url}/v1"),
            "api_key": UPSTREAM_SECRET,
        }),
    )
    .await;
    admin_post(
        &client,
        &harness,
        "/admin/v1/resources/model",
        json!({
            "name": ALIAS,
            "spec": { "provider_key": "main", "upstream_model": upstream_model },
        }),
    )
    .await;
    let key = admin_post(
        &client,
        &harness,
        "/admin/v1/api-keys",
        json!({ "name": "dev", "allowed_models": [ALIAS] }),
    )
    .await;

    poll_once(&harness.state).await;

    Harness {
        caller_key: key["key"].as_str().expect("plaintext key").to_string(),
        ..harness
    }
}

/// An Anthropic upstream behind the OpenAI-compatible proxy.
async fn harness(mode: Mode) -> Harness {
    boot(
        |recorder| {
            Router::new()
                .route("/v1/messages", post(fake_messages))
                .with_state(Upstream { mode, recorder })
        },
        "anthropic",
        "claude-sonnet-4",
    )
    .await
}

/// An OpenAI-compatible upstream behind the Anthropic Messages endpoint.
async fn openai_harness() -> Harness {
    boot(
        |recorder| {
            Router::new()
                .route("/v1/chat/completions", post(fake_openai_chat))
                .with_state(recorder)
        },
        "openai_compatible",
        "gpt-4o-mini",
    )
    .await
}

// --------------------------------------------------------------- outbound

#[tokio::test]
async fn requests_go_out_as_messages_requests_and_answers_come_back_as_chat_completions() {
    let harness = harness(Mode::Text).await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/chat/completions", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .json(&json!({
            "model": ALIAS,
            "messages": [
                { "role": "system", "content": "Be brief." },
                { "role": "user", "content": "Hello" },
            ],
        }))
        .send()
        .await
        .expect("chat request");

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("chat json");
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["id"], "chatcmpl-msg_1");
    assert_eq!(
        body["model"], ALIAS,
        "the client sees the alias it asked for"
    );
    assert_eq!(body["choices"][0]["message"]["role"], "assistant");
    assert_eq!(body["choices"][0]["message"]["content"], "Hello there");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
    assert_eq!(body["usage"]["prompt_tokens"], 8);
    assert_eq!(body["usage"]["completion_tokens"], 4);
    assert_eq!(body["usage"]["total_tokens"], 12);

    let calls = harness.recorder.calls();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.api_key.as_deref(), Some(UPSTREAM_SECRET));
    assert_eq!(call.version.as_deref(), Some("2023-06-01"));
    assert_eq!(
        call.authorization, None,
        "the caller key never reaches the upstream"
    );
    assert_eq!(call.body["model"], "claude-sonnet-4");
    assert_eq!(call.body["system"], "Be brief.");
    assert_eq!(
        call.body["max_tokens"], 4096,
        "the Messages API requires a limit, so one is defaulted"
    );
    assert_eq!(call.body["messages"][0]["role"], "user");
    assert_eq!(call.body["messages"][0]["content"][0]["type"], "text");
    assert_eq!(call.body["messages"][0]["content"][0]["text"], "Hello");
    assert!(call.body.get("stream").is_none());
}

#[tokio::test]
async fn anthropic_events_become_openai_chunks() {
    let harness = harness(Mode::Text).await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/chat/completions", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .json(&json!({
            "model": ALIAS,
            "stream": true,
            "stream_options": { "include_usage": true },
            "messages": [{ "role": "user", "content": "Hello" }],
        }))
        .send()
        .await
        .expect("chat request");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );

    let body = response.text().await.expect("stream body");
    assert!(body.contains("chat.completion.chunk"), "{body}");
    assert!(body.contains(r#""content":"Hi""#), "{body}");
    assert!(body.contains(r#""finish_reason":"stop""#), "{body}");
    assert!(body.contains(r#""total_tokens":10"#), "{body}");
    assert!(body.contains("data: [DONE]"), "{body}");

    assert!(!body.contains("message_start"), "{body}");
    assert!(!body.contains("content_block_delta"), "{body}");
    assert!(!body.contains("event:"), "{body}");

    let calls = harness.recorder.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body["stream"], true);
}

#[tokio::test]
async fn tool_calls_are_translated_in_both_directions() {
    let harness = harness(Mode::Tools).await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/chat/completions", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .json(&json!({
            "model": ALIAS,
            "messages": [{ "role": "user", "content": "weather in Paris?" }],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Look up weather",
                    "parameters": {
                        "type": "object",
                        "properties": { "location": { "type": "string" } },
                    },
                },
            }],
            "tool_choice": "required",
        }))
        .send()
        .await
        .expect("chat request");

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("chat json");
    let message = &body["choices"][0]["message"];
    assert_eq!(message["content"], "Checking.");
    assert_eq!(message["tool_calls"][0]["id"], "toolu_1");
    assert_eq!(message["tool_calls"][0]["type"], "function");
    assert_eq!(message["tool_calls"][0]["function"]["name"], "get_weather");
    assert_eq!(
        message["tool_calls"][0]["function"]["arguments"],
        r#"{"location":"Paris"}"#
    );
    assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");

    let calls = harness.recorder.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body["tools"][0]["name"], "get_weather");
    assert_eq!(calls[0].body["tools"][0]["input_schema"]["type"], "object");
    assert_eq!(calls[0].body["tool_choice"], json!({ "type": "any" }));
}

#[tokio::test]
async fn upstream_errors_keep_their_status_and_message() {
    let harness = harness(Mode::Error).await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/chat/completions", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .json(&json!({
            "model": ALIAS,
            "messages": [{ "role": "user", "content": "Hello" }],
        }))
        .send()
        .await
        .expect("chat request");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.expect("error json");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(body["error"]["message"], "bad model");
    assert!(body["error"]["param"].is_null());
    assert!(body["error"]["code"].is_null());
}

#[tokio::test]
async fn untranslatable_requests_are_rejected_before_the_upstream() {
    let harness = harness(Mode::Text).await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/chat/completions", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .json(&json!({
            "model": ALIAS,
            "messages": [{ "role": "assistant", "content": "Hello" }],
        }))
        .send()
        .await
        .expect("chat request");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.expect("error json");
    assert_eq!(body["error"]["code"], "invalid_request");
    assert!(
        body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("first message"),
        "{body}"
    );
    assert!(
        harness.recorder.calls().is_empty(),
        "nothing untranslatable reaches the upstream"
    );
}

#[tokio::test]
async fn anthropic_models_do_not_serve_embeddings() {
    let harness = harness(Mode::Text).await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/embeddings", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .json(&json!({ "model": ALIAS, "input": "hello" }))
        .send()
        .await
        .expect("embeddings request");

    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    let body: Value = response.json().await.expect("error json");
    assert_eq!(body["error"]["code"], "not_implemented");
    assert!(harness.recorder.calls().is_empty());
}

// ---------------------------------------------------------------- inbound

#[tokio::test]
async fn inbound_messages_reach_an_openai_upstream_and_come_back_anthropic_shaped() {
    let harness = openai_harness().await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/messages", harness.proxy))
        .header("x-api-key", &harness.caller_key)
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": ALIAS,
            "max_tokens": 64,
            "system": "Be brief.",
            "messages": [{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }],
        }))
        .send()
        .await
        .expect("messages request");

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("messages json");
    assert_eq!(body["type"], "message");
    assert_eq!(body["role"], "assistant");
    assert_eq!(body["model"], ALIAS);
    assert_eq!(body["content"][0]["type"], "text");
    assert_eq!(body["content"][0]["text"], "Hello there");
    assert_eq!(body["stop_reason"], "end_turn");
    assert_eq!(body["usage"]["input_tokens"], 8);
    assert_eq!(body["usage"]["output_tokens"], 4);

    let calls = harness.recorder.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].authorization.as_deref(),
        Some("Bearer sk-upstream-secret"),
        "the caller key is replaced by the provider secret"
    );
    assert_eq!(calls[0].body["model"], "gpt-4o-mini");
    assert_eq!(calls[0].body["max_tokens"], 64);
    let messages = calls[0].body["messages"].as_array().expect("messages");
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], "Be brief.");
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[1]["content"], "Hello");
}

#[tokio::test]
async fn inbound_streams_come_back_as_anthropic_events() {
    let harness = openai_harness().await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/messages", harness.proxy))
        .header("x-api-key", &harness.caller_key)
        .json(&json!({
            "model": ALIAS,
            "max_tokens": 64,
            "stream": true,
            "messages": [{ "role": "user", "content": "Hello" }],
        }))
        .send()
        .await
        .expect("messages request");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );

    let body = response.text().await.expect("stream body");
    assert!(body.starts_with("event: message_start"), "{body}");
    assert!(body.contains("event: content_block_start"), "{body}");
    assert!(body.contains(r#""type":"text_delta""#), "{body}");
    assert!(body.contains(r#""text":"Hi""#), "{body}");
    assert!(body.contains("event: content_block_stop"), "{body}");
    assert!(body.contains(r#""stop_reason":"end_turn""#), "{body}");
    assert!(body.contains(r#""output_tokens":3"#), "{body}");
    assert!(body.contains("event: message_stop"), "{body}");

    assert!(!body.contains("chat.completion.chunk"), "{body}");
    assert!(!body.contains("[DONE]"), "{body}");

    let calls = harness.recorder.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body["stream"], true);
    assert_eq!(calls[0].body["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn anthropic_to_anthropic_passes_through_untouched() {
    let harness = harness(Mode::Text).await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/messages", harness.proxy))
        .header("x-api-key", &harness.caller_key)
        .json(&json!({
            "model": ALIAS,
            "max_tokens": 64,
            "system": "Be brief.",
            "messages": [{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }],
        }))
        .send()
        .await
        .expect("messages request");

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("messages json");
    assert_eq!(
        body["id"], "msg_1",
        "the upstream reply is relayed without being re-shaped"
    );
    assert_eq!(body["type"], "message");
    assert_eq!(body["content"][0]["text"], "Hello there");

    let calls = harness.recorder.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].api_key.as_deref(), Some(UPSTREAM_SECRET));
    assert_eq!(calls[0].version.as_deref(), Some("2023-06-01"));
    assert_eq!(
        calls[0].authorization, None,
        "the caller key never reaches the upstream"
    );
    assert_eq!(calls[0].body["model"], "claude-sonnet-4");
    assert_eq!(calls[0].body["system"], "Be brief.");
    assert_eq!(calls[0].body["max_tokens"], 64);
}

#[tokio::test]
async fn inbound_requests_need_a_caller_key() {
    let harness = openai_harness().await;
    let client = reqwest::Client::new();
    let url = format!("{}/v1/messages", harness.proxy);
    let body = json!({
        "model": ALIAS,
        "max_tokens": 64,
        "messages": [{ "role": "user", "content": "Hello" }],
    });

    let anonymous = client.post(&url).json(&body).send().await.expect("request");
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let json: Value = anonymous.json().await.expect("error json");
    assert_eq!(json["type"], "error");
    assert_eq!(json["error"]["type"], "authentication_error");

    let wrong = client
        .post(&url)
        .header("x-api-key", "ki_not-a-real-key")
        .json(&body)
        .send()
        .await
        .expect("request");
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    assert!(
        harness.recorder.calls().is_empty(),
        "rejected requests never reach the upstream"
    );
}

#[tokio::test]
async fn inbound_errors_use_the_anthropic_shape() {
    let harness = openai_harness().await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/messages", harness.proxy))
        .header("x-api-key", &harness.caller_key)
        .json(&json!({
            "model": ALIAS,
            "max_tokens": 64,
            "messages": [{ "role": "system", "content": "Hello" }],
        }))
        .send()
        .await
        .expect("messages request");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.expect("error json");
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("unsupported message role"),
        "{body}"
    );
    assert!(harness.recorder.calls().is_empty());
}
