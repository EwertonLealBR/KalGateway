//! End to end: the console endpoints on the control listener.

use std::sync::Arc;

use axum::http::StatusCode;
use kalgateway_core::SnapshotHandle;
use kalgateway_crypto::MasterKey;
use kalgateway_obs::Metrics;
use kalgateway_runtime::RuntimeHandle;
use kalgateway_server::app::{control_router, AppState};
use kalgateway_server::poller::poll_once;
use kalgateway_store::{KalStore, LibsqlStore, StoreTarget};
use tokio::net::TcpListener;

const MASTER: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
const ADMIN_TOKEN: &str = "admin-test-token";

async fn serve(router: axum::Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    format!("http://{addr}")
}

struct Fixture {
    control: String,
    _dir: tempfile::TempDir,
}

/// A gateway with an empty store and no upstream.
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

    let state = Arc::new(AppState::new(
        store,
        SnapshotHandle::default(),
        RuntimeHandle::default(),
        Arc::new(Metrics::new("test")),
        Some(MasterKey::from_hex(MASTER).expect("master key")),
    ));
    poll_once(&state).await;

    let control = serve(control_router(state, ADMIN_TOKEN.to_string())).await;
    Fixture { control, _dir: dir }
}

#[tokio::test]
async fn status_and_metrics_are_behind_the_admin_token() {
    let fx = fixture().await;
    let client = reqwest::Client::new();
    let status_url = format!("{}/admin/v1/status", fx.control);
    let metrics_url = format!("{}/admin/v1/metrics", fx.control);

    let anonymous = client.get(&status_url).send().await.expect("status");
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let wrong = client
        .get(&status_url)
        .bearer_auth("not-the-token")
        .send()
        .await
        .expect("status");
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let status = client
        .get(&status_url)
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .expect("status");
    assert_eq!(status.status(), StatusCode::OK);
    let body: serde_json::Value = status.json().await.expect("json");
    assert_eq!(body["service"], "kalgateway");
    assert!(body["runtime"]["models"].is_number(), "{body}");
    assert!(body["snapshot"]["resources"].is_object(), "{body}");

    let anonymous_metrics = client.get(&metrics_url).send().await.expect("metrics");
    assert_eq!(anonymous_metrics.status(), StatusCode::UNAUTHORIZED);

    let metrics = client
        .get(&metrics_url)
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .expect("metrics");
    assert_eq!(metrics.status(), StatusCode::OK);
    let text = metrics.text().await.expect("text");
    assert!(text.contains("kalgateway_snapshot_revision"), "{text}");
}

#[tokio::test]
async fn the_console_page_is_served_or_says_why_not() {
    let fx = fixture().await;
    let response = reqwest::Client::new()
        .get(format!("{}/console", fx.control))
        .send()
        .await
        .expect("console");

    if response.status() == StatusCode::OK {
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(content_type.starts_with("text/html"), "{content_type}");
        let html = response.text().await.expect("html");
        assert!(html.contains("KalGateway console"), "{html}");
    } else {
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let text = response.text().await.expect("text");
        assert!(text.contains("not built into this binary"), "{text}");
    }
}

#[tokio::test]
async fn a_file_outside_the_bundle_is_not_found() {
    let fx = fixture().await;
    let response = reqwest::Client::new()
        .get(format!("{}/console/nope.js", fx.control))
        .send()
        .await
        .expect("asset");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
