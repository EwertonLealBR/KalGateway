//! End to end: the MCP and A2A gateways, against stand-in upstreams.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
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
const UPSTREAM_TOKEN_ENV: &str = "KALGATEWAY_TEST_MCP_TOKEN";
const MISSING_TOKEN_ENV: &str = "KALGATEWAY_TEST_MCP_TOKEN_MISSING";

/// One request an upstream was sent.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(seen, _)| seen == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A stand-in upstream that records what it was sent.
#[derive(Clone)]
struct Upstream {
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Upstream {
    fn new() -> Self {
        Self {
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn record(&self, method: &Method, uri: &Uri, headers: &HeaderMap, body: &Value) {
        let headers = headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        self.seen.lock().expect("lock").push(Seen {
            method: method.to_string(),
            path: uri.path().to_string(),
            headers,
            body: body.clone(),
        });
    }

    fn calls(&self) -> Vec<Seen> {
        self.seen.lock().expect("lock").clone()
    }

    fn count(&self) -> usize {
        self.seen.lock().expect("lock").len()
    }
}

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

/// A stand-in MCP server: two tools, a streamed answer, a legacy stream and a
/// session teardown.
async fn mcp_handle(
    State(upstream): State<Upstream>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    upstream.record(&method, &uri, &headers, &payload);

    match method {
        Method::GET => sse("event: endpoint\ndata: /messages\n\n".to_string()),
        Method::DELETE => StatusCode::NO_CONTENT.into_response(),
        Method::POST => {
            let id = payload.get("id").cloned().unwrap_or(Value::Null);
            let name = payload.get("method").and_then(Value::as_str).unwrap_or("");
            match name {
                "tools/list" => {
                    let result = json!({
                        "resultType": "complete",
                        "tools": [tool("search"), tool("delete_everything")],
                        "ttlMs": 0,
                        "cacheScope": "public",
                    });
                    let envelope = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                    if headers.contains_key("x-stream") {
                        sse(format!("event: message\ndata: {envelope}\n\n"))
                    } else {
                        Json(envelope).into_response()
                    }
                }
                "tools/call" => {
                    let tool = payload
                        .pointer("/params/name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if tool == "stream" {
                        let first = json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": { "resultType": "complete", "content": [{ "type": "text", "text": "one" }] },
                        });
                        let second = json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": { "resultType": "complete", "content": [{ "type": "text", "text": "two" }] },
                        });
                        sse(format!("data: {first}\n\ndata: {second}\n\n"))
                    } else {
                        Json(json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": {
                                "resultType": "complete",
                                "content": [{ "type": "text", "text": "found 3 results" }],
                                "isError": false,
                            },
                        }))
                        .into_response()
                    }
                }
                "server/discover" => Json(json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {
                        "resultType": "complete",
                        "supportedVersions": ["2026-07-28"],
                        "capabilities": { "tools": {} },
                        "_meta": { "io.modelcontextprotocol/serverInfo": { "name": "stand-in", "version": "1.0.0" } },
                        "ttlMs": 0,
                        "cacheScope": "public",
                    },
                }))
                .into_response(),
                _ if id.is_null() => StatusCode::ACCEPTED.into_response(),
                _ => Json(json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": { "code": -32601, "message": "Method not found" },
                }))
                .into_response(),
            }
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

/// A stand-in A2A agent: a 1.0 card, a JSON-RPC answer and a stream.
async fn a2a_rpc(
    State(upstream): State<Upstream>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    upstream.record(&method, &uri, &headers, &payload);
    let id = payload.get("id").cloned().unwrap_or(Value::Null);
    let task = json!({
        "id": "task-1",
        "contextId": "ctx-1",
        "status": { "state": "TASK_STATE_COMPLETED" },
    });
    match payload.get("method").and_then(Value::as_str).unwrap_or("") {
        "SendMessage" => {
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "task": task } })).into_response()
        }
        "SendStreamingMessage" => {
            let first = json!({ "jsonrpc": "2.0", "id": id, "result": { "task": task } });
            let second = json!({
                "jsonrpc": "2.0", "id": id,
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
        _ => Json(json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": -32601, "message": "Method not found" },
        }))
        .into_response(),
    }
}

async fn a2a_card(
    State(upstream): State<Upstream>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    upstream.record(&method, &uri, &headers, &Value::Null);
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
        "skills": [{ "id": "answers", "name": "Answers", "description": "Answers questions", "tags": [] }],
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

struct Fixture {
    proxy: String,
    control: String,
    state: SharedState,
    mcp: Upstream,
    a2a: Upstream,
    _dir: tempfile::TempDir,
}

/// A gateway in front of a stand-in MCP server and a stand-in A2A agent, with
/// both kinds of resource and four caller keys.
async fn fixture() -> Fixture {
    std::env::set_var(UPSTREAM_TOKEN_ENV, "upstream-secret");

    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("kalgateway.db");
    let store = LibsqlStore::open(&StoreTarget::Local {
        path: path.to_string_lossy().into_owned(),
    })
    .await
    .expect("open store");
    store.migrate().await.expect("migrate");
    let store: Arc<dyn KalStore> = Arc::new(store);

    let mcp = Upstream::new();
    let mcp_url = serve(
        Router::new()
            .route("/mcp", any(mcp_handle))
            .with_state(mcp.clone()),
    )
    .await;
    let a2a = Upstream::new();
    let a2a_url = serve(
        Router::new()
            .route("/rpc", any(a2a_rpc))
            .route("/.well-known/agent-card.json", any(a2a_card))
            .with_state(a2a.clone()),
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
        .with_usage(usage),
    );
    poll_once(&state).await;

    let proxy = serve(proxy_router(state.clone())).await;
    let control = serve(control_router(state.clone(), ADMIN_TOKEN.to_string())).await;
    let fixture = Fixture {
        proxy,
        control,
        state,
        mcp,
        a2a,
        _dir: dir,
    };

    fixture
        .create(
            "/admin/v1/resources/mcp_server",
            json!({
                "name": "search",
                "spec": {
                    "url": format!("{mcp_url}/mcp"),
                    "auth_token_env": UPSTREAM_TOKEN_ENV,
                    "allowed_tools": ["search"],
                    "allowed_origins": ["https://app.example"],
                },
            }),
        )
        .await;
    fixture
        .create(
            "/admin/v1/resources/mcp_server",
            json!({
                "name": "open",
                "spec": { "url": format!("{mcp_url}/mcp"), "allowed_tools": ["*"] },
            }),
        )
        .await;
    fixture
        .create(
            "/admin/v1/resources/mcp_server",
            json!({
                "name": "locked",
                "spec": {
                    "url": format!("{mcp_url}/mcp"),
                    "allowed_tools": ["*"],
                    "auth_token_env": MISSING_TOKEN_ENV,
                },
            }),
        )
        .await;
    fixture
        .create(
            "/admin/v1/resources/a2a_agent",
            json!({ "name": "support", "spec": { "url": format!("{a2a_url}/rpc") } }),
        )
        .await;
    fixture
        .create(
            "/admin/v1/resources/a2a_agent",
            json!({ "name": "billing", "spec": { "url": format!("{a2a_url}/rpc") } }),
        )
        .await;
    fixture
        .create(
            "/admin/v1/resources/limit_policy",
            json!({ "name": "one-a-minute", "spec": { "requests_per_minute": 1 } }),
        )
        .await;
    poll_once(&fixture.state).await;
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

    async fn caller_key(&self, body: Value) -> String {
        let (status, json) = self
            .admin(reqwest::Method::POST, "/admin/v1/api-keys", body)
            .await;
        assert_eq!(status, StatusCode::CREATED, "{json}");
        // A key the request path has not loaded yet is not a key it knows.
        poll_once(&self.state).await;
        json["key"].as_str().expect("key").to_string()
    }

    async fn post(
        &self,
        path: &str,
        key: Option<&str>,
        headers: &[(&str, &str)],
        body: Value,
    ) -> reqwest::Response {
        let mut request = reqwest::Client::new()
            .post(format!("{}{path}", self.proxy))
            .json(&body);
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send().await.expect("proxy request")
    }

    async fn get(&self, path: &str, key: &str) -> reqwest::Response {
        reqwest::Client::new()
            .get(format!("{}{path}", self.proxy))
            .bearer_auth(key)
            .send()
            .await
            .expect("proxy request")
    }

    async fn delete(&self, path: &str, key: &str) -> reqwest::Response {
        reqwest::Client::new()
            .delete(format!("{}{path}", self.proxy))
            .bearer_auth(key)
            .send()
            .await
            .expect("proxy request")
    }
}

fn list_request(id: i64) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/list",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1.0.0" },
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        },
    })
}

fn call_request(id: i64, name: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": { "name": name, "arguments": { "q": "widgets" } },
    })
}

/// The headers a 2026-07-28 client mirrors onto a tools/call request.
fn call_headers(name: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/call"),
        ("mcp-name", name),
        ("accept", "application/json, text/event-stream"),
    ]
}

#[tokio::test]
async fn an_mcp_listing_is_relayed_with_only_the_allowed_tools() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let response = fixture
        .post(
            "/mcp/search",
            Some(&key),
            &[
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "tools/list"),
                ("accept", "application/json, text/event-stream"),
            ],
            list_request(1),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("json");

    let tools = body["result"]["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1, "{body}");
    assert_eq!(tools[0]["name"], json!("search"));
    assert_eq!(body["result"]["resultType"], json!("complete"));

    let seen = fixture.mcp.calls();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/mcp");
    assert_eq!(
        seen[0].body["method"],
        json!("tools/list"),
        "the body is relayed as the client sent it"
    );
    assert_eq!(
        seen[0].header("authorization"),
        Some("Bearer upstream-secret"),
        "the gateway sends its own credential, never the caller key"
    );
    assert_eq!(seen[0].header("mcp-method"), Some("tools/list"));
    assert_eq!(
        seen[0].header("mcp-protocol-version"),
        Some("2026-07-28"),
        "the client's protocol headers are relayed"
    );
}

#[tokio::test]
async fn a_streamed_mcp_listing_is_filtered_too() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let response = fixture
        .post(
            "/mcp/search",
            Some(&key),
            &[
                ("x-stream", "1"),
                ("accept", "application/json, text/event-stream"),
            ],
            list_request(2),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    let text = response.text().await.expect("text");
    assert!(text.starts_with("event: message\n"), "{text}");
    assert!(text.contains("\"search\""), "{text}");
    assert!(!text.contains("delete_everything"), "{text}");
}

#[tokio::test]
async fn a_call_to_a_tool_that_is_not_allowed_never_reaches_the_server() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let response = fixture
        .post(
            "/mcp/search",
            Some(&key),
            &call_headers("delete_everything"),
            call_request(3, "delete_everything"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["id"], json!(3));
    assert_eq!(body["error"]["code"], json!(-32602));
    assert_eq!(
        body["error"]["message"],
        json!("Unknown tool: delete_everything")
    );
    assert_eq!(fixture.mcp.count(), 0, "the upstream was never called");

    let allowed = fixture
        .post(
            "/mcp/search",
            Some(&key),
            &call_headers("search"),
            call_request(4, "search"),
        )
        .await;
    assert_eq!(allowed.status(), StatusCode::OK);
    let body: Value = allowed.json().await.expect("json");
    assert_eq!(
        body["result"]["content"][0]["text"],
        json!("found 3 results")
    );
    assert_eq!(fixture.mcp.count(), 1);
}

#[tokio::test]
async fn an_mcp_stream_reaches_the_client_as_it_is() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let response = fixture
        .post(
            "/mcp/open",
            Some(&key),
            &[("accept", "application/json, text/event-stream")],
            call_request(5, "stream"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        response
            .headers()
            .get("x-accel-buffering")
            .and_then(|value| value.to_str().ok()),
        Some("no"),
        "the header that keeps a proxy from buffering a stream is relayed"
    );
    let text = response.text().await.expect("text");
    assert!(text.contains("\"one\""), "{text}");
    assert!(text.contains("\"two\""), "{text}");
    assert_eq!(text.matches("data:").count(), 2, "{text}");
}

#[tokio::test]
async fn an_mcp_header_that_disagrees_with_the_body_is_refused() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let response = fixture
        .post(
            "/mcp/open",
            Some(&key),
            &call_headers("search"),
            call_request(6, "delete_everything"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], json!(-32020));
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("mcp-name")),
        "{body}"
    );
    assert_eq!(fixture.mcp.count(), 0);
}

#[tokio::test]
async fn an_mcp_request_from_a_browser_origin_must_be_allowed() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let refused = fixture
        .post(
            "/mcp/search",
            Some(&key),
            &[("origin", "https://evil.example")],
            list_request(7),
        )
        .await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(fixture.mcp.count(), 0);

    let allowed = fixture
        .post(
            "/mcp/search",
            Some(&key),
            &[("origin", "https://app.example")],
            list_request(8),
        )
        .await;
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(fixture.mcp.count(), 1);
    assert_eq!(
        fixture.mcp.calls()[0].header("origin"),
        None,
        "the gateway checks the origin and does not pass it on"
    );
}

#[tokio::test]
async fn an_mcp_call_needs_a_key_and_a_server_the_key_may_reach() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;
    let narrow = fixture
        .caller_key(json!({
            "name": "narrow",
            "allowed_mcp_servers": ["search"],
            "allowed_a2a_agents": ["billing"],
        }))
        .await;

    let denied = fixture.caller_key(json!({"name":"unassigned"})).await;
    let response = fixture
        .post("/mcp/open", Some(&denied), &[], list_request(8))
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let anonymous = fixture.post("/mcp/open", None, &[], list_request(9)).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let unknown = fixture
        .post("/mcp/nope", Some(&key), &[], list_request(10))
        .await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    let forbidden = fixture
        .post("/mcp/open", Some(&narrow), &[], list_request(11))
        .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let permitted = fixture
        .post("/mcp/search", Some(&narrow), &[], list_request(12))
        .await;
    assert_eq!(permitted.status(), StatusCode::OK);
    assert_eq!(
        fixture.mcp.count(),
        1,
        "only the permitted call reached the server"
    );
}

#[tokio::test]
async fn the_methods_a_legacy_mcp_client_uses_are_relayed() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let initialized = fixture
        .post(
            "/mcp/open",
            Some(&key),
            &[("accept", "application/json, text/event-stream")],
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "legacy", "version": "1.0.0" },
                },
            }),
        )
        .await;
    assert_eq!(initialized.status(), StatusCode::OK);
    let body: Value = initialized.json().await.expect("json");
    assert_eq!(
        body["error"]["code"],
        json!(-32601),
        "the stand-in has no initialize"
    );

    let notification = fixture
        .post(
            "/mcp/open",
            Some(&key),
            &[],
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;
    assert_eq!(notification.status(), StatusCode::ACCEPTED);
    assert!(notification.text().await.expect("text").is_empty());

    let stream = fixture.get("/mcp/open", &key).await;
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(
        stream
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    assert!(stream
        .text()
        .await
        .expect("text")
        .contains("event: endpoint"));

    let teardown = fixture.delete("/mcp/open", &key).await;
    assert_eq!(teardown.status(), StatusCode::NO_CONTENT);

    let methods: Vec<String> = fixture
        .mcp
        .calls()
        .into_iter()
        .map(|seen| seen.method)
        .collect();
    assert_eq!(methods, vec!["POST", "POST", "GET", "DELETE"]);
}

#[tokio::test]
async fn an_mcp_call_obeys_the_keys_request_limit() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "limited", "allowed_mcp_servers":["*"], "limit_policy": "one-a-minute" }))
        .await;

    let first = fixture
        .post("/mcp/open", Some(&key), &[], list_request(13))
        .await;
    assert_eq!(first.status(), StatusCode::OK);

    let second = fixture
        .post("/mcp/open", Some(&key), &[], list_request(14))
        .await;
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(second.headers().contains_key("retry-after"));
    assert_eq!(fixture.mcp.count(), 1);
}

#[tokio::test]
async fn an_mcp_call_fails_closed_without_the_upstream_credential() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let response = fixture
        .post("/mcp/locked", Some(&key), &[], list_request(15))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body: Value = response.json().await.expect("json");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains(MISSING_TOKEN_ENV)),
        "{body}"
    );
    assert_eq!(
        fixture.mcp.count(),
        0,
        "the server was never called without a credential"
    );
}

#[tokio::test]
async fn an_a2a_call_and_a_stream_are_relayed() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let send = json!({
        "jsonrpc": "2.0", "id": 1, "method": "SendMessage",
        "params": {
            "message": {
                "messageId": "m-1",
                "role": "ROLE_USER",
                "parts": [{ "text": "where is my order" }],
            },
        },
    });
    let response = fixture
        .post("/a2a/support", Some(&key), &[("a2a-version", "1.0")], send)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["result"]["task"]["id"], json!("task-1"));

    let stream = fixture
        .post(
            "/a2a/support",
            Some(&key),
            &[("a2a-version", "1.0")],
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "SendStreamingMessage",
                "params": { "message": { "messageId": "m-2", "role": "ROLE_USER", "parts": [] } },
            }),
        )
        .await;
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(
        stream
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    let text = stream.text().await.expect("text");
    assert!(text.contains("\"task\""), "{text}");
    assert!(text.contains("\"statusUpdate\""), "{text}");

    let seen = fixture.a2a.calls();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].header("a2a-version"), Some("1.0"));
    assert_eq!(
        seen[0].header("authorization"),
        None,
        "the caller key never reaches the agent"
    );
}

#[tokio::test]
async fn an_a2a_card_points_at_the_gateway() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let response = fixture
        .get("/a2a/support/.well-known/agent-card.json", &key)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("application/json")
    );
    let card: Value = response.json().await.expect("json");

    let host = fixture.proxy.trim_start_matches("http://").to_string();
    let interfaces = card["supportedInterfaces"].as_array().expect("interfaces");
    assert_eq!(interfaces.len(), 1, "the gRPC interface is dropped: {card}");
    assert_eq!(
        interfaces[0]["url"],
        json!(format!("http://{host}/a2a/support"))
    );
    assert_eq!(interfaces[0]["protocolBinding"], json!("JSONRPC"));
    assert!(card.get("signatures").is_none(), "{card}");
    assert_eq!(card["name"], json!("Support"));
    assert_eq!(card["version"], json!("1.2.0"));
}

#[tokio::test]
async fn an_a2a_call_needs_a_key_and_an_agent_the_key_may_reach() {
    let fixture = fixture().await;
    let narrow = fixture
        .caller_key(json!({
            "name": "narrow",
            "allowed_mcp_servers": ["search"],
            "allowed_a2a_agents": ["billing"],
        }))
        .await;
    let send = json!({
        "jsonrpc": "2.0", "id": 1, "method": "SendMessage",
        "params": { "message": { "messageId": "m-1", "role": "ROLE_USER", "parts": [] } },
    });

    let anonymous = fixture.post("/a2a/support", None, &[], send.clone()).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let unknown = fixture
        .post("/a2a/nope", Some(&narrow), &[], send.clone())
        .await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    let forbidden = fixture
        .post("/a2a/support", Some(&narrow), &[], send.clone())
        .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let permitted = fixture.post("/a2a/billing", Some(&narrow), &[], send).await;
    assert_eq!(permitted.status(), StatusCode::OK);
    assert_eq!(fixture.a2a.count(), 1);

    let card = fixture
        .get("/a2a/support/.well-known/agent-card.json", &narrow)
        .await;
    assert_eq!(card.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_body_that_is_not_a_json_rpc_request_is_refused() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let not_json = reqwest::Client::new()
        .post(format!("{}/mcp/open", fixture.proxy))
        .bearer_auth(&key)
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .expect("request");
    assert_eq!(not_json.status(), StatusCode::BAD_REQUEST);
    let body: Value = not_json.json().await.expect("json");
    assert_eq!(body["error"]["code"], json!(-32700));

    let no_method = fixture
        .post(
            "/a2a/support",
            Some(&key),
            &[],
            json!({ "jsonrpc": "2.0", "id": 1 }),
        )
        .await;
    assert_eq!(no_method.status(), StatusCode::BAD_REQUEST);
    let body: Value = no_method.json().await.expect("json");
    assert_eq!(body["error"]["code"], json!(-32600));
    assert_eq!(fixture.mcp.count() + fixture.a2a.count(), 0);
}

#[tokio::test]
async fn the_admin_api_refuses_a_gateway_spec_it_cannot_use() {
    let fixture = fixture().await;

    for (kind, spec) in [
        ("mcp_server", json!({ "url": "ftp://mcp.example" })),
        (
            "mcp_server",
            json!({ "url": "https://mcp.example", "timeout_ms": 1 }),
        ),
        (
            "mcp_server",
            json!({ "url": "https://mcp.example", "headers": { "Authorization": "Bearer x" } }),
        ),
        ("a2a_agent", json!({ "url": "agent.example/rpc" })),
        (
            "a2a_agent",
            json!({ "url": "https://agent.example", "unknown": 1 }),
        ),
    ] {
        let (status, body) = fixture
            .admin(
                reqwest::Method::POST,
                &format!("/admin/v1/resources/{kind}"),
                json!({ "name": "bad", "spec": spec }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {body}");
    }

    let (status, body) = fixture
        .admin(
            reqwest::Method::POST,
            "/admin/v1/api-keys",
            json!({ "name": "dev", "allowed_mcp_servers": ["nope"] }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("mcp_server nope does not exist")),
        "{body}"
    );
}

#[tokio::test]
async fn a_gateway_call_is_counted_and_does_not_become_a_usage_event() {
    let fixture = fixture().await;
    let key = fixture
        .caller_key(json!({ "name": "dev","allowed_mcp_servers":["*"],"allowed_a2a_agents":["*"] }))
        .await;

    let response = fixture
        .post("/mcp/open", Some(&key), &[], list_request(16))
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let text = fixture.state.metrics.encode_text();
    assert!(text.contains("kalgateway_gateway_requests_total"), "{text}");
    assert!(text.contains("surface=\"mcp\""), "{text}");

    let (status, usage) = fixture
        .admin(
            reqwest::Method::GET,
            "/admin/v1/usage?limit=10",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        usage["data"].as_array().map(Vec::len),
        Some(0),
        "gateway calls carry no tokens and are not usage events: {usage}"
    );
}

#[tokio::test]
async fn an_omitted_tool_list_denies_calls() {
    let fixture = fixture().await;
    fixture
        .create(
            "/admin/v1/resources/mcp_server",
            json!({
                "name":"no-tools","spec":{"url":"http://127.0.0.1:9/mcp"}
            }),
        )
        .await;
    let key = fixture
        .caller_key(json!({"name":"test","allowed_mcp_servers":["no-tools"]}))
        .await;
    let response = fixture
        .post(
            "/mcp/no-tools",
            Some(&key),
            &call_headers("search"),
            call_request(1, "search"),
        )
        .await;
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        -32602
    );
}
