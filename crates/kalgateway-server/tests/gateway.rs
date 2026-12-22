//! End to end: provision through the control API, then call the proxy.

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

#[derive(Clone, Default)]
struct Upstream {
    seen: Arc<Mutex<Vec<(String, Value)>>>,
    /// The headers of every request, for the tests that check what was sent upstream.
    headers: Arc<Mutex<Vec<HeaderMap>>>,
}

async fn fake_chat(
    State(upstream): State<Upstream>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    upstream
        .seen
        .lock()
        .expect("lock")
        .push((authorization, body.clone()));
    upstream.headers.lock().expect("lock").push(headers.clone());

    if body["stall"] == true {
        std::future::pending::<()>().await;
    }
    let model = body["model"].as_str().unwrap_or_default().to_string();
    if body["stream"].as_bool().unwrap_or(false) {
        let chunk = json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "model": model,
            "choices": [{ "index": 0, "delta": { "content": "hi" } }],
        });
        let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
        ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
    } else {
        Json(json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "model": model,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "hi" },
                "finish_reason": "stop",
            }],
            "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 },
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
    upstream: Upstream,
    upstream_url: String,
    caller_key: String,
    /// Keeps the temporary store on disk for the length of the test.
    _dir: tempfile::TempDir,
}

async fn admin_post(client: &reqwest::Client, harness: &Harness, path: &str, body: Value) -> Value {
    let response = client
        .post(format!("{}{path}", harness.control))
        .bearer_auth(ADMIN_TOKEN)
        .json(&body)
        .send()
        .await
        .expect("admin request");
    let status = response.status();
    let text = response.text().await.expect("admin body");
    assert_eq!(status, StatusCode::CREATED, "{path}: {text}");
    serde_json::from_str(&text).expect("admin json")
}

/// Boot a gateway against a temporary store and a fake upstream, then provision
/// a provider key, two models and a caller key restricted to one of them.
async fn harness() -> Harness {
    harness_with_config(Default::default()).await
}

async fn harness_with_config(config: kalgateway_server::config::ProxyConfig) -> Harness {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("kalgateway.db");
    let store = LibsqlStore::open(&StoreTarget::Local {
        path: path.to_string_lossy().into_owned(),
    })
    .await
    .expect("open store");
    store.migrate().await.expect("migrate");
    let store: Arc<dyn KalStore> = Arc::new(store);

    let upstream = Upstream::default();
    let upstream_url = serve(
        Router::new()
            .route("/v1/chat/completions", post(fake_chat))
            .with_state(upstream.clone()),
    )
    .await;

    let writer = kalgateway_usage::UsageRecorder::spawn(
        store.clone(),
        1,
        std::time::Duration::from_millis(10),
    );
    let state = Arc::new(
        AppState::configured(
            store,
            SnapshotHandle::default(),
            RuntimeHandle::default(),
            Arc::new(Metrics::new("test")),
            Some(MasterKey::from_hex(MASTER).expect("master key")),
            config,
        )
        .with_usage(writer),
    );
    poll_once(&state).await;

    let proxy = serve(proxy_router(state.clone())).await;
    let control = serve(control_router(state.clone(), ADMIN_TOKEN.to_string())).await;
    let harness = Harness {
        proxy,
        control,
        state,
        upstream,
        upstream_url: upstream_url.clone(),
        caller_key: String::new(),
        _dir: dir,
    };

    let client = reqwest::Client::new();
    admin_post(
        &client,
        &harness,
        "/admin/v1/provider-keys",
        json!({
            "name": "fake-main",
            "provider": "openai_compatible",
            "base_url": format!("{upstream_url}/v1"),
            "api_key": "sk-upstream",
        }),
    )
    .await;
    admin_post(
        &client,
        &harness,
        "/admin/v1/resources/model",
        json!({ "name": "alpha", "spec": { "provider_key": "fake-main", "upstream_model": "gpt-4o-mini" } }),
    )
    .await;
    admin_post(
        &client,
        &harness,
        "/admin/v1/resources/model",
        json!({ "name": "beta", "spec": { "provider_key": "fake-main", "upstream_model": "gpt-4o" } }),
    )
    .await;
    let key = admin_post(
        &client,
        &harness,
        "/admin/v1/api-keys",
        json!({ "name": "dev", "allowed_models": ["alpha"] }),
    )
    .await;

    poll_once(&harness.state).await;

    Harness {
        caller_key: key["key"].as_str().expect("plaintext key").to_string(),
        ..harness
    }
}

#[tokio::test]
async fn control_api_provisions_what_the_proxy_needs() {
    let harness = harness().await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/chat/completions", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .json(&json!({ "model": "alpha", "messages": [{ "role": "user", "content": "hello" }] }))
        .send()
        .await
        .expect("chat request");

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("chat json");
    assert_eq!(
        body["model"], "gpt-4o-mini",
        "the upstream model name is sent upstream"
    );
    assert_eq!(body["choices"][0]["message"]["content"], "hi");

    let seen = harness.upstream.seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].0, "Bearer sk-upstream",
        "the caller key never reaches the upstream"
    );
    assert_eq!(seen[0].1["model"], "gpt-4o-mini");
    assert_eq!(seen[0].1["messages"][0]["content"], "hello");
}

#[tokio::test]
async fn streaming_responses_are_relayed_as_server_sent_events() {
    let harness = harness().await;
    let client = reqwest::Client::new();

    let response = client
        .post(format!("{}/v1/chat/completions", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .json(&json!({ "model": "alpha", "stream": true, "messages": [] }))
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
    assert!(body.contains("data: [DONE]"), "{body}");
}

#[tokio::test]
async fn caller_keys_and_model_allow_lists_are_enforced() {
    let harness = harness().await;
    let client = reqwest::Client::new();
    let url = format!("{}/v1/chat/completions", harness.proxy);
    let body = json!({ "model": "alpha", "messages": [] });

    let anonymous = client.post(&url).json(&body).send().await.expect("request");
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let wrong = client
        .post(&url)
        .bearer_auth("ki_not-a-real-key")
        .json(&body)
        .send()
        .await
        .expect("request");
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let forbidden = client
        .post(&url)
        .bearer_auth(&harness.caller_key)
        .json(&json!({ "model": "beta", "messages": [] }))
        .send()
        .await
        .expect("request");
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let unknown = client
        .post(&url)
        .bearer_auth(&harness.caller_key)
        .json(&json!({ "model": "gamma", "messages": [] }))
        .send()
        .await
        .expect("request");
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    let missing_model = client
        .post(&url)
        .bearer_auth(&harness.caller_key)
        .json(&json!({ "messages": [] }))
        .send()
        .await
        .expect("request");
    assert_eq!(missing_model.status(), StatusCode::BAD_REQUEST);

    assert!(
        harness.upstream.seen.lock().expect("lock").is_empty(),
        "rejected requests never reach the upstream"
    );
}

#[tokio::test]
async fn model_listing_respects_the_allow_list() {
    let harness = harness().await;
    let client = reqwest::Client::new();

    let response = client
        .get(format!("{}/v1/models", harness.proxy))
        .bearer_auth(&harness.caller_key)
        .send()
        .await
        .expect("models request");
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await.expect("models json");
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter_map(|model| model["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["alpha"]);
    assert_eq!(body["data"][0]["owned_by"], "openai_compatible");
}

#[tokio::test]
async fn control_api_rejects_bad_tokens_and_broken_references() {
    let harness = harness().await;
    let client = reqwest::Client::new();

    let unauthorized = client
        .get(format!("{}/admin/v1/resources", harness.control))
        .bearer_auth("wrong-token")
        .send()
        .await
        .expect("request");
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let dangling = client
        .post(format!("{}/admin/v1/resources/model", harness.control))
        .bearer_auth(ADMIN_TOKEN)
        .json(&json!({ "name": "orphan", "spec": { "provider_key": "missing", "upstream_model": "x" } }))
        .send()
        .await
        .expect("request");
    assert_eq!(dangling.status(), StatusCode::BAD_REQUEST);

    let dedicated = client
        .post(format!(
            "{}/admin/v1/resources/provider_key",
            harness.control
        ))
        .bearer_auth(ADMIN_TOKEN)
        .json(&json!({ "name": "x", "spec": {} }))
        .send()
        .await
        .expect("request");
    assert_eq!(dedicated.status(), StatusCode::BAD_REQUEST);

    let listed = client
        .get(format!("{}/admin/v1/api-keys", harness.control))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .expect("request");
    let body: Value = listed.json().await.expect("json");
    assert_eq!(body["data"].as_array().expect("array").len(), 1);
    assert!(
        body["data"][0].get("key_hash").is_none(),
        "key hashes are never exposed"
    );
}

/// A Llama-family model on an OpenAI-compatible host: the key's own headers
/// reach the upstream, and its Authorization header replaces the sealed secret.
#[tokio::test]
async fn a_provider_key_can_carry_its_own_headers() {
    let harness = harness().await;
    let client = reqwest::Client::new();

    admin_post(
        &client,
        &harness,
        "/admin/v1/provider-keys",
        json!({
            "name": "llama-host",
            "provider": "openai_compatible",
            "base_url": format!("{}/v1", harness.upstream_url),
            "headers": { "x-tenant": "team-a", "authorization": "Bearer host-token" },
            "api_key": "sk-unused",
        }),
    )
    .await;
    admin_post(
        &client,
        &harness,
        "/admin/v1/resources/model",
        json!({
            "name": "llama",
            "spec": {
                "provider_key": "llama-host",
                "upstream_model": "meta-llama/Llama-3.3-70B-Instruct",
            },
        }),
    )
    .await;
    let key = admin_post(
        &client,
        &harness,
        "/admin/v1/api-keys",
        json!({ "name": "llama-dev", "allowed_models": ["llama"] }),
    )
    .await;
    poll_once(&harness.state).await;

    let response = client
        .post(format!("{}/v1/chat/completions", harness.proxy))
        .bearer_auth(key["key"].as_str().expect("plaintext key"))
        .json(&json!({ "model": "llama", "messages": [{ "role": "user", "content": "hello" }] }))
        .send()
        .await
        .expect("chat request");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("chat json");
    assert_eq!(body["model"], "meta-llama/Llama-3.3-70B-Instruct");

    let seen = harness.upstream.seen.lock().expect("lock").clone();
    let (authorization, upstream_body) = seen.last().expect("one upstream call");
    assert_eq!(
        authorization, "Bearer host-token",
        "the key's own Authorization header wins over the sealed secret"
    );
    assert_eq!(upstream_body["model"], "meta-llama/Llama-3.3-70B-Instruct");

    let headers = harness.upstream.headers.lock().expect("lock").clone();
    let tenant = headers
        .last()
        .and_then(|headers| headers.get("x-tenant"))
        .and_then(|value| value.to_str().ok());
    assert_eq!(
        tenant,
        Some("team-a"),
        "the key's headers are sent upstream"
    );
}

#[tokio::test]
async fn edge_limits_cover_streams_and_leave_health_checks_available() {
    use axum::body::Body;
    use axum::http::Request;
    use kalgateway_server::app::status_value;
    use tower::ServiceExt;

    let config = serde_yaml_ng::from_str("max_in_flight: 1\nmax_body_bytes: 128").unwrap();
    let gateway = harness_with_config(config).await;
    let proxy = proxy_router(gateway.state.clone());
    let call = |body: String| {
        Request::post("/v1/chat/completions")
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", gateway.caller_key),
            )
            .body(Body::from(body))
            .unwrap()
    };
    let large = proxy.clone().oneshot(call("x".repeat(129))).await.unwrap();
    assert_eq!(large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    drop(large);

    let stream = proxy
        .clone()
        .oneshot(call(r#"{"model":"alpha","stream":true}"#.into()))
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(status_value(&gateway.state).await["proxy"]["in_flight"], 1);
    let busy = proxy.clone().oneshot(call("{}".into())).await.unwrap();
    assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(busy.headers()[header::RETRY_AFTER], "1");
    assert!(gateway
        .state
        .metrics
        .encode_text()
        .contains("kalgateway_overloaded_total 1"));
    assert_eq!(gateway.upstream.seen.lock().unwrap().len(), 1);
    let probe = Request::get("/readyz").body(Body::empty()).unwrap();
    assert_eq!(
        proxy.clone().oneshot(probe).await.unwrap().status(),
        StatusCode::OK
    );
    drop(stream);
    let next = proxy
        .oneshot(call(r#"{"model":"alpha"}"#.into()))
        .await
        .unwrap();
    assert_eq!(next.status(), StatusCode::OK);
    let answer = axum::body::to_bytes(next.into_body(), 4096).await.unwrap();
    assert!(!answer.is_empty());
    assert_eq!(status_value(&gateway.state).await["proxy"]["in_flight"], 0);
}

#[tokio::test]
async fn upstream_read_timeout_ends_a_stalled_call() {
    let config = serde_yaml_ng::from_str("read_timeout_ms: 100").unwrap();
    let gateway = harness_with_config(config).await;
    let response = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", gateway.proxy))
        .bearer_auth(&gateway.caller_key)
        .json(&json!({"model":"alpha", "stall":true}))
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
}

#[path = "support/compatibility.rs"]
mod compatibility;

#[tokio::test]
async fn oversized_answers_are_refused_before_relay() {
    let h = harness_with_config(serde_yaml_ng::from_str("max_response_bytes: 64").unwrap()).await;
    let r = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", h.proxy))
        .bearer_auth(&h.caller_key)
        .json(&json!({"model":"alpha","messages":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    assert!(!r.text().await.unwrap().contains("chatcmpl-1"));
}

#[tokio::test]
async fn personal_permissions_and_actor_are_bound_to_the_token() {
    let h = harness().await;
    let config=serde_yaml_ng::from_str("alice: {token_env: VIEW, role: viewer}\nben: {token_env: OPS, role: operator}\ncai: {token_env: ROOT, role: admin}").unwrap();
    let token = |name: &str| format!("individual-credential-for-{name}");
    assert!(kalgateway_admin::Access::resolve(&config, None, |_| Some(token("same"))).is_err());
    let access =
        kalgateway_admin::Access::resolve(&config, None, |name| Some(token(name))).unwrap();
    let url = serve(kalgateway_server::app::control_router_with_access(
        h.state.clone(),
        access,
    ))
    .await;
    let c = reqwest::Client::new();
    let get = |path: &str| {
        c.get(format!("{url}/admin/v1/{path}"))
            .bearer_auth(token("VIEW"))
    };
    let status: Value = get("status").send().await.unwrap().json().await.unwrap();
    assert_eq!(status["identity"], json!({"name":"alice","role":"viewer"}));
    assert_eq!(
        get("usage/daily").send().await.unwrap().status(),
        StatusCode::OK
    );
    let grant = |name: &str| {
        c.post(format!("{url}/admin/v1/api-keys"))
            .bearer_auth(token(name))
            .json(&json!({"name":"new-key"}))
    };
    for name in ["VIEW", "OPS"] {
        assert_eq!(
            grant(name).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        grant("ROOT").send().await.unwrap().status(),
        StatusCode::CREATED
    );
    let write = |name: &str| {
        c.post(format!("{url}/admin/v1/resources/limit_policy"))
            .bearer_auth(token(name))
            .header("x-actor", "forged")
            .json(&json!({"name":"new-policy","spec":{"requests_per_minute":10}}))
    };
    assert_eq!(
        write("VIEW").send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        write("OPS").send().await.unwrap().status(),
        StatusCode::CREATED
    );
    let changes: Value = get("changes").send().await.unwrap().json().await.unwrap();
    assert_eq!(
        changes["data"].as_array().unwrap().last().unwrap()["actor"],
        "ben"
    );
}

#[tokio::test]
async fn provider_slot_is_held_until_stream_is_dropped() {
    use axum::{body::Body, http::Request};
    use kalgateway_server::app::status_value;
    use tower::ServiceExt;
    let config = serde_yaml_ng::from_str(
        "upstreams:\n  fake-main: {min: 1, initial: 1, max: 1, target_ms: 1000}",
    )
    .unwrap();
    let gateway = harness_with_config(config).await;
    let proxy = proxy_router(gateway.state.clone());
    let call = || {
        Request::post("/v1/chat/completions")
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", gateway.caller_key),
            )
            .body(Body::from(r#"{"model":"alpha","stream":true}"#))
            .unwrap()
    };
    let stream = proxy.clone().oneshot(call()).await.unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    let busy = proxy.clone().oneshot(call()).await.unwrap();
    assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(busy.headers()[header::RETRY_AFTER], "1");
    let status = status_value(&gateway.state).await;
    assert_eq!(status["proxy"]["upstreams"]["active"], 1);
    assert_eq!(status["proxy"]["upstreams"]["refused"], 1);
    assert_eq!(gateway.upstream.seen.lock().unwrap().len(), 1);
    drop(stream);
    assert_eq!(
        proxy.oneshot(call()).await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn playground_requires_caller_key_and_accounts_for_disconnected_streams() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let gateway = harness().await;
    let control = control_router(gateway.state.clone(), ADMIN_TOKEN.into());
    let call = |key: &str| {
        Request::post("/console-api/v1/chat/completions")
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .body(Body::from(r#"{"model":"alpha","stream":true}"#))
            .unwrap()
    };
    assert_eq!(
        control
            .clone()
            .oneshot(call(ADMIN_TOKEN))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let stream = control
        .clone()
        .oneshot(call(&gateway.caller_key))
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    let id = stream.headers()["x-kalgateway-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    drop(stream);
    let client = reqwest::Client::new();
    for _ in 0..50 {
        gateway.state.usage.as_ref().unwrap().flush().await;
        let response: Value = client
            .get(format!(
                "{}/admin/v1/usage?request_id={id}",
                gateway.control
            ))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        if response["data"][0]["request_id"] == id {
            assert_eq!(response["data"][0]["status"], "499");
            assert_eq!(response["data"].as_array().unwrap().len(), 1);
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("missing usage after cancellation");
}
