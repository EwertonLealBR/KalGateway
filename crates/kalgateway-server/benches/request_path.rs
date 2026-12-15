//! The request path, end to end, against a stand-in upstream on loopback.
//!
//! Every benchmark drives the proxy router the binary serves, through tower's
//! `oneshot`, so what is measured is the gateway's own work plus one loopback
//! HTTP round trip to a stand-in that answers at once. It says nothing about
//! any model provider, and nothing about another gateway.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use criterion::{criterion_group, criterion_main, Criterion};
use kalgateway_core::SnapshotHandle;
use kalgateway_crypto::MasterKey;
use kalgateway_obs::Metrics;
use kalgateway_runtime::RuntimeHandle;
use kalgateway_server::app::{control_router, proxy_router, AppState};
use kalgateway_server::poller::poll_once;
use kalgateway_store::{KalStore, LibsqlStore, StoreTarget};
use kalgateway_usage::UsageRecorder;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tower::ServiceExt;

const MASTER: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const ADMIN_TOKEN: &str = "bench-admin-token";
const UPSTREAM_TOKEN_ENV: &str = "KALGATEWAY_BENCH_MCP_TOKEN";

fn sse(body: String) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("x-accel-buffering", "no")
        .body(Body::from(body))
        .expect("response")
}

fn tool(name: &str) -> Value {
    json!({
        "name": name,
        "title": name,
        "description": format!("the {name} tool"),
        "inputSchema": { "type": "object", "additionalProperties": false },
    })
}

/// A stand-in model provider: one completion, or a three-event stream.
async fn chat_completions(body: Bytes) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let usage = json!({ "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 });
    if payload.get("stream").and_then(Value::as_bool) == Some(true) {
        let chunk = json!({
            "id": "chatcmpl-bench",
            "object": "chat.completion.chunk",
            "model": model,
            "choices": [{ "index": 0, "delta": { "content": "hello" }, "finish_reason": null }],
        });
        let last = json!({
            "id": "chatcmpl-bench",
            "object": "chat.completion.chunk",
            "model": model,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
            "usage": usage,
        });
        return sse(format!("data: {chunk}\n\ndata: {last}\n\ndata: [DONE]\n\n"));
    }
    Json(json!({
        "id": "chatcmpl-bench",
        "object": "chat.completion",
        "model": model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "hello from the stand-in" },
            "finish_reason": "stop",
        }],
        "usage": usage,
    }))
    .into_response()
}

/// A stand-in MCP server: two tools, one of which the gateway withholds.
async fn mcp(body: Bytes) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let id = payload.get("id").cloned().unwrap_or(Value::Null);
    match payload.get("method").and_then(Value::as_str).unwrap_or("") {
        "tools/list" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "resultType": "complete", "tools": [tool("search"), tool("delete_everything")] },
        }))
        .into_response(),
        "tools/call" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "resultType": "complete",
                "content": [{ "type": "text", "text": "found 3 results" }],
                "isError": false,
            },
        }))
        .into_response(),
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

/// A stand-in A2A agent: a JSON-RPC answer, or a two-event stream.
async fn a2a_rpc(body: Bytes) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let id = payload.get("id").cloned().unwrap_or(Value::Null);
    let task = json!({
        "id": "task-1",
        "contextId": "ctx-1",
        "status": { "state": "TASK_STATE_COMPLETED" },
    });
    match payload.get("method").and_then(Value::as_str).unwrap_or("") {
        "SendStreamingMessage" => {
            let first = json!({ "jsonrpc": "2.0", "id": id.clone(), "result": { "task": task } });
            let second = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "statusUpdate": {
                        "taskId": "task-1",
                        "contextId": "ctx-1",
                        "status": { "state": "TASK_STATE_COMPLETED" },
                    },
                },
            });
            sse(format!("data: {first}\n\ndata: {second}\n\n"))
        }
        _ => {
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "task": task } })).into_response()
        }
    }
}

/// A 1.0 agent card with a binding the gateway cannot relay and a signature.
async fn a2a_card() -> Response {
    Json(json!({
        "name": "Support",
        "description": "Answers support questions",
        "version": "1.2.0",
        "supportedInterfaces": [
            { "url": "http://agent.invalid/rpc", "protocolBinding": "JSONRPC", "protocolVersion": "1.0" },
            { "url": "http://agent.invalid:50051", "protocolBinding": "GRPC", "protocolVersion": "1.0" },
        ],
        "capabilities": { "streaming": true, "pushNotifications": false, "extendedAgentCard": false },
        "defaultInputModes": ["text/plain"],
        "defaultOutputModes": ["text/plain"],
        "skills": [],
        "signatures": [{ "protected": "x", "signature": "y" }],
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

fn request(
    method: &str,
    uri: &str,
    key: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(key) = key {
        builder = builder.header("authorization", format!("Bearer {key}"));
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(value) => Body::from(serde_json::to_vec(&value).expect("body")),
        None => Body::empty(),
    };
    builder.body(body).expect("request")
}

async fn call(router: &Router, request: Request<Body>) -> (StatusCode, Bytes) {
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, body)
}

async fn admin_post(control: &Router, path: &str, body: Value) -> Value {
    let (status, bytes) = call(
        control,
        request("POST", path, Some(ADMIN_TOKEN), &[], Some(body)),
    )
    .await;
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::CREATED, "{path}: {json}");
    json
}

struct Fixture {
    proxy: Router,
    key: String,
    budget_key: String,
    _dir: tempfile::TempDir,
}

/// A gateway in front of one stand-in that answers as a model provider, an MCP
/// server and an A2A agent, with one caller key that may reach all three.
async fn fixture() -> Fixture {
    std::env::set_var(UPSTREAM_TOKEN_ENV, "upstream-secret");

    let dir = tempfile::tempdir().expect("temp dir");
    let store = LibsqlStore::open(&StoreTarget::Local {
        path: dir
            .path()
            .join("kalgateway.db")
            .to_string_lossy()
            .into_owned(),
    })
    .await
    .expect("open store");
    store.migrate().await.expect("migrate");
    let store: Arc<dyn KalStore> = Arc::new(store);

    let upstream = serve(
        Router::new()
            .route("/v1/chat/completions", any(chat_completions))
            .route("/mcp", any(mcp))
            .route("/rpc", any(a2a_rpc))
            .route("/.well-known/agent-card.json", any(a2a_card)),
    )
    .await;

    let usage = UsageRecorder::spawn(store.clone(), 500, Duration::from_secs(60));
    let state = Arc::new(
        AppState::new(
            store,
            SnapshotHandle::default(),
            RuntimeHandle::default(),
            Arc::new(Metrics::new("bench")),
            Some(MasterKey::from_hex(MASTER).expect("master key")),
        )
        .with_usage(usage),
    );
    poll_once(&state).await;

    let control = control_router(state.clone(), ADMIN_TOKEN.to_string());
    admin_post(
        &control,
        "/admin/v1/provider-keys",
        json!({
            "name": "bench",
            "provider": "openai_compatible",
            "base_url": format!("{upstream}/v1"),
            "api_key": "sk-bench",
        }),
    )
    .await;
    admin_post(
        &control,
        "/admin/v1/resources/model",
        json!({
            "name": "bench-model",
            "spec": {
                "provider_key": "bench",
                "upstream_model": "up-model",
                "pricing": { "input_micros_per_1k": 150, "output_micros_per_1k": 600 },
            },
        }),
    )
    .await;
    admin_post(
        &control,
        "/admin/v1/resources/mcp_server",
        json!({
            "name": "search",
            "spec": {
                "url": format!("{upstream}/mcp"),
                "auth_token_env": UPSTREAM_TOKEN_ENV,
                "allowed_tools": ["search"],
            },
        }),
    )
    .await;
    admin_post(
        &control,
        "/admin/v1/resources/a2a_agent",
        json!({ "name": "support", "spec": { "url": format!("{upstream}/rpc") } }),
    )
    .await;
    let key = admin_post(
        &control,
        "/admin/v1/api-keys",
        json!({
            "name": "bench",
            "allowed_models": ["bench-model"],
            "allowed_mcp_servers": ["search"],
            "allowed_a2a_agents": ["support"],
        }),
    )
    .await["key"]
        .as_str()
        .expect("key")
        .to_string();

    let budget_caller = admin_post(
        &control,
        "/admin/v1/api-keys",
        json!({"name":"bench-agent", "allowed_models":["bench-model"]}),
    )
    .await;
    for scope in ["agent", "team"] {
        admin_post(
            &control, "/admin/v1/resources/budget",
            json!({"name":scope, "spec":{"scope":scope,"caller_key_ids":[budget_caller["id"]],
                "daily_micros":1_000_000_000u64,"weekly_micros":2_000_000_000u64,"monthly_micros":5_000_000_000u64}}),
        ).await;
    }
    poll_once(&state).await;

    Fixture {
        proxy: proxy_router(state),
        key,
        budget_key: budget_caller["key"]
            .as_str()
            .expect("budget key")
            .to_string(),
        _dir: dir,
    }
}

fn chat_body() -> Value {
    json!({ "model": "bench-model", "messages": [{ "role": "user", "content": "hello" }] })
}

fn chat_stream_body() -> Value {
    json!({
        "model": "bench-model",
        "messages": [{ "role": "user", "content": "hello" }],
        "stream": true,
    })
}

fn mcp_list_body() -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })
}

fn mcp_call_body(name: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": name, "arguments": { "q": "widgets" } },
    })
}

fn a2a_send_body() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "SendMessage",
        "params": { "message": { "messageId": "m-1", "role": "ROLE_USER", "parts": [] } },
    })
}

const LIST_HEADERS: &[(&str, &str)] = &[
    ("mcp-protocol-version", "2026-07-28"),
    ("mcp-method", "tools/list"),
    ("accept", "application/json, text/event-stream"),
];

fn call_headers(name: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/call"),
        ("mcp-name", name),
        ("accept", "application/json, text/event-stream"),
    ]
}

fn request_path(c: &mut Criterion) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let fixture = runtime.block_on(fixture());

    c.bench_function("unauthorized_request", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, _) = call(
                &fixture.proxy,
                request("POST", "/v1/chat/completions", None, &[], Some(chat_body())),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        })
    });

    c.bench_function("models_listing", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, body) = call(
                &fixture.proxy,
                request("GET", "/v1/models", Some(&fixture.key), &[], None),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(!body.is_empty());
        })
    });

    c.bench_function("chat_completion", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, body) = call(
                &fixture.proxy,
                request(
                    "POST",
                    "/v1/chat/completions",
                    Some(&fixture.key),
                    &[],
                    Some(chat_body()),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(!body.is_empty());
        })
    });

    // Keep the payload, upstream and usage recorder identical for both arms.
    for (label, key) in [
        ("spending/unbudgeted", &fixture.key),
        ("spending/agent_and_team", &fixture.budget_key),
    ] {
        c.bench_function(label, |b| {
            b.to_async(&runtime).iter(|| async {
                let mut body = chat_body();
                body["max_tokens"] = json!(128);
                let req = request("POST", "/v1/chat/completions", Some(key), &[], Some(body));
                let (status, _) = call(&fixture.proxy, req).await;
                assert_eq!(status, StatusCode::OK);
            })
        });
    }

    c.bench_function("chat_completion_stream", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, body) = call(
                &fixture.proxy,
                request(
                    "POST",
                    "/v1/chat/completions",
                    Some(&fixture.key),
                    &[],
                    Some(chat_stream_body()),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                body.starts_with(b"data: "),
                "the stream is relayed as events"
            );
        })
    });

    c.bench_function("mcp_tools_list_filtered", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, body) = call(
                &fixture.proxy,
                request(
                    "POST",
                    "/mcp/search",
                    Some(&fixture.key),
                    LIST_HEADERS,
                    Some(mcp_list_body()),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(!body.is_empty());
        })
    });

    c.bench_function("mcp_refused_tool", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, body) = call(
                &fixture.proxy,
                request(
                    "POST",
                    "/mcp/search",
                    Some(&fixture.key),
                    &call_headers("delete_everything"),
                    Some(mcp_call_body("delete_everything")),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(body.starts_with(b"{"), "a refusal is a JSON-RPC error");
        })
    });

    c.bench_function("mcp_tool_call_relay", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, body) = call(
                &fixture.proxy,
                request(
                    "POST",
                    "/mcp/search",
                    Some(&fixture.key),
                    &call_headers("search"),
                    Some(mcp_call_body("search")),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(!body.is_empty());
        })
    });

    c.bench_function("a2a_send_relay", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, body) = call(
                &fixture.proxy,
                request(
                    "POST",
                    "/a2a/support",
                    Some(&fixture.key),
                    &[("a2a-version", "1.0")],
                    Some(a2a_send_body()),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(!body.is_empty());
        })
    });

    c.bench_function("a2a_card_rewrite", |b| {
        b.to_async(&runtime).iter(|| async {
            let (status, body) = call(
                &fixture.proxy,
                // The card names the gateway's own endpoint, so the request must
                // carry the Host a real client sends; tower's oneshot adds none.
                request(
                    "GET",
                    "/a2a/support/.well-known/agent-card.json",
                    Some(&fixture.key),
                    &[("host", "127.0.0.1:8000")],
                    None,
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(!body.is_empty());
        })
    });
}

criterion_group!(benches, request_path);
criterion_main!(benches);
