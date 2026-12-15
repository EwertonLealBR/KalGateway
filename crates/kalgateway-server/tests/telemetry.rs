//! End to end: a proxied request opens spans a collector can use.

use std::sync::{Arc, Mutex};

use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use kalgateway_core::SnapshotHandle;
use kalgateway_crypto::MasterKey;
use kalgateway_obs::Metrics;
use kalgateway_runtime::RuntimeHandle;
use kalgateway_server::app::{control_router, proxy_router, AppState};
use kalgateway_server::poller::poll_once;
use kalgateway_store::{KalStore, LibsqlStore, StoreTarget};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::Subscriber;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

const MASTER: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const ADMIN_TOKEN: &str = "admin-test-token";

/// Span names and the fields recorded on any span.
#[derive(Clone, Default)]
struct Captured {
    spans: Arc<Mutex<Vec<String>>>,
    fields: Arc<Mutex<Vec<String>>>,
}

impl Captured {
    fn names(&self) -> Vec<String> {
        self.spans.lock().expect("lock").clone()
    }

    fn recorded(&self) -> Vec<String> {
        self.fields.lock().expect("lock").clone()
    }
}

struct FieldNames(Vec<String>);

impl Visit for FieldNames {
    fn record_debug(&mut self, field: &Field, _value: &dyn std::fmt::Debug) {
        self.0.push(field.name().to_string());
    }
}

impl<S: Subscriber> Layer<S> for Captured {
    fn on_new_span(&self, attrs: &Attributes<'_>, _id: &Id, _ctx: Context<'_, S>) {
        self.spans
            .lock()
            .expect("lock")
            .push(attrs.metadata().name().to_string());
    }

    fn on_record(&self, _id: &Id, values: &Record<'_>, _ctx: Context<'_, S>) {
        let mut names = FieldNames(Vec::new());
        values.record(&mut names);
        self.fields.lock().expect("lock").extend(names.0);
    }
}

async fn fake_chat(Json(body): Json<Value>) -> Response {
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

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    format!("http://{addr}")
}

async fn admin_post(control: &str, path: &str, body: Value) -> Value {
    let response = reqwest::Client::new()
        .post(format!("{control}{path}"))
        .bearer_auth(ADMIN_TOKEN)
        .json(&body)
        .send()
        .await
        .expect("admin request");
    assert_eq!(response.status(), 201, "{path}");
    response.json().await.expect("admin json")
}

struct Fixture {
    proxy: String,
    key: String,
    _dir: tempfile::TempDir,
}

/// A gateway in front of a fake upstream, with one priced model and one caller key.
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

    let upstream = serve(Router::new().route("/v1/chat/completions", post(fake_chat))).await;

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

    admin_post(
        &control,
        "/admin/v1/provider-keys",
        json!({
            "name": "pk",
            "provider": "openai_compatible",
            "base_url": format!("{upstream}/v1"),
            "api_key": "sk-upstream",
        }),
    )
    .await;
    admin_post(
        &control,
        "/admin/v1/resources/model",
        json!({
            "name": "alpha",
            "spec": {
                "provider_key": "pk",
                "upstream_model": "up-alpha",
                "pricing": { "input_micros_per_1k": 1000, "output_micros_per_1k": 2000 },
            },
        }),
    )
    .await;
    let key = admin_post(
        &control,
        "/admin/v1/api-keys",
        json!({ "name": "dev", "allowed_models": ["alpha"] }),
    )
    .await;

    poll_once(&state).await;

    Fixture {
        proxy,
        key: key["key"].as_str().expect("plaintext key").to_string(),
        _dir: dir,
    }
}

#[tokio::test]
async fn a_proxied_request_opens_a_request_span_and_an_upstream_span() {
    let fx = fixture().await;
    let captured = Captured::default();
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let response = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", fx.proxy))
        .bearer_auth(&fx.key)
        .json(&json!({
            "model": "alpha",
            "messages": [{ "role": "user", "content": "hello" }],
        }))
        .send()
        .await
        .expect("chat request");
    assert_eq!(response.status(), 200);

    let spans = captured.names();
    assert!(
        spans.iter().any(|name| name == "kalgateway.request"),
        "{spans:?}"
    );
    assert!(
        spans.iter().any(|name| name == "kalgateway.upstream"),
        "{spans:?}"
    );

    let fields = captured.recorded();
    for expected in [
        "caller_id",
        "client_model",
        "target_model",
        "status",
        "upstream_status",
        "input_tokens",
        "output_tokens",
        "cost_micros",
    ] {
        assert!(
            fields.iter().any(|name| name == expected),
            "{expected} was never recorded: {fields:?}"
        );
    }
}
