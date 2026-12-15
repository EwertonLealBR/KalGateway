//! End to end: two gateways in front of one remote database.
//!
//! The stand-in server in the store's test support speaks the Hrana protocol the
//! libSQL remote client uses, in front of a local database file, so these tests drive
//! the real client, the real protocol and the real gateway wiring — everything except a
//! Turso server itself.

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
use kalgateway_server::config::Config;
use kalgateway_server::poller::poll_once;
use kalgateway_usage::UsageRecorder;
use serde_json::{json, Value};
use tokio::net::TcpListener;

// The store's own stand-in for a remote Turso server, shared rather than copied.
#[path = "../../kalgateway-store/tests/support/hrana.rs"]
mod hrana;

use hrana::HranaStub;

const MASTER: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const ADMIN_TOKEN: &str = "admin-test-token";
const TOKEN: &str = "stand-in-token";
const REPLY: &str = "from the upstream";

/// An upstream that records what it was sent and answers with a fixed reply.
#[derive(Clone)]
struct Fake {
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Fake {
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
            "message": { "role": "assistant", "content": REPLY },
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

/// One remote database and the upstream every gateway in front of it calls.
struct Remote {
    stub: HranaStub,
    upstream: Fake,
    upstream_url: String,
    _dir: tempfile::TempDir,
}

async fn remote() -> Remote {
    let dir = tempfile::tempdir().expect("temp dir");
    let stub = HranaStub::start(&dir.path().join("remote.db"), TOKEN).await;
    let upstream = Fake {
        seen: Arc::new(Mutex::new(Vec::new())),
    };
    let upstream_url = serve(
        Router::new()
            .route("/v1/chat/completions", post(fake_chat))
            .with_state(upstream.clone()),
    )
    .await;
    Remote {
        stub,
        upstream,
        upstream_url,
        _dir: dir,
    }
}

/// The bootstrap file a gateway would be started with.
fn bootstrap(url: &str, token: &str) -> String {
    format!("store:\n  url: {url}\n  auth_token: {token}\n")
}

/// One gateway, with its own store connection, usage writer and listeners.
struct Gateway {
    proxy: String,
    control: String,
    state: SharedState,
    usage: Arc<UsageRecorder>,
}

impl Gateway {
    /// Open the remote store the bootstrap file names, bring its schema up to date,
    /// load the first runtime and serve the proxy and control listeners.
    async fn open(url: &str, token: &str) -> Self {
        let config: Config = serde_yaml_ng::from_str(&bootstrap(url, token)).expect("valid config");
        let store = kalgateway_server::open_store(&config)
            .await
            .expect("open the remote store");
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
        Self {
            proxy,
            control,
            state,
            usage,
        }
    }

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

    async fn provider_key(&self, upstream_url: &str) {
        self.create(
            "/admin/v1/provider-keys",
            json!({
                "name": "pk",
                "provider": "openai_compatible",
                "base_url": format!("{upstream_url}/v1"),
                "api_key": "sk-upstream",
            }),
        )
        .await;
    }

    async fn model(&self, name: &str) {
        self.create(
            "/admin/v1/resources/model",
            json!({
                "name": name,
                "spec": { "provider_key": "pk", "upstream_model": "up-alpha" },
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
async fn a_change_written_on_one_gateway_is_live_on_the_other() {
    let remote = remote().await;
    let first = Gateway::open(remote.stub.url(), remote.stub.token()).await;
    let second = Gateway::open(remote.stub.url(), remote.stub.token()).await;

    // Everything is written through the first gateway's control API.
    first.provider_key(&remote.upstream_url).await;
    first.model("alpha").await;
    let key = first.caller_key(&["alpha", "beta"]).await;

    // The second gateway polls the same revision, so the key it never saw
    // authenticates there and the model it never loaded answers.
    second.reload().await;
    let response = second.chat(&key, "alpha", "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["choices"][0]["message"]["content"], REPLY);
    assert_eq!(remote.upstream.count(), 1);

    // And the other way round: a model written through the second gateway
    // is live on the first.
    second.model("beta").await;
    first.reload().await;
    let response = first.chat(&key, "beta", "hello again").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(remote.upstream.count(), 2);

    let (status, json) = first
        .admin(
            reqwest::Method::GET,
            "/admin/v1/resources?kind=model",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<&str> = json["data"]
        .as_array()
        .expect("data")
        .iter()
        .filter_map(|resource| resource["name"].as_str())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        names.contains(&"alpha") && names.contains(&"beta"),
        "{names:?}"
    );
}

#[tokio::test]
async fn usage_written_by_one_gateway_is_read_by_the_other() {
    let remote = remote().await;
    let first = Gateway::open(remote.stub.url(), remote.stub.token()).await;
    let second = Gateway::open(remote.stub.url(), remote.stub.token()).await;

    first.provider_key(&remote.upstream_url).await;
    first.model("alpha").await;
    let key = first.caller_key(&["alpha"]).await;
    second.reload().await;

    let response = second.chat(&key, "alpha", "hello").await;
    assert_eq!(response.status(), StatusCode::OK);

    // The second gateway served the call and wrote the event; the first reads
    // it back out of the same remote table.
    second.usage.flush().await;
    let events = first.usage_events().await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["status"], "200");
    assert_eq!(events[0]["model"], "alpha");
    assert_eq!(events[0]["input_tokens"], 10);
}

#[tokio::test]
async fn a_remote_database_is_opened_from_the_bootstrap_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stub = HranaStub::start(&dir.path().join("remote.db"), TOKEN).await;
    let path = dir.path().join("kalgateway.yaml");
    std::fs::write(&path, bootstrap(stub.url(), stub.token())).expect("write the file");

    let config = Config::load(&path).expect("config");
    let store = kalgateway_server::open_store(&config)
        .await
        .expect("open the store");
    assert_eq!(store.schema_version().await.expect("version"), 6);
    store.health().await.expect("health");
    assert_eq!(store.revision().await.expect("revision"), 0);
}

#[tokio::test]
async fn a_wrong_token_stops_the_gateway_at_startup() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stub = HranaStub::start(&dir.path().join("remote.db"), TOKEN).await;
    let config: Config =
        serde_yaml_ng::from_str(&bootstrap(stub.url(), "not-the-token")).expect("valid config");

    let err = match kalgateway_server::open_store(&config).await {
        Ok(_) => panic!("the server should refuse the token"),
        Err(err) => err,
    };
    let chain = format!("{err:#}");
    assert!(chain.contains("401"), "{chain}");
}
