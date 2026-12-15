//! The web console and the same-origin endpoints it reads.
//!
//! The console is a static bundle built from the console directory and
//! embedded in the binary. It is served from the control listener, so it
//! reaches the control API on its own origin and needs no cross-origin access.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;

use crate::app::{status_value, SharedState};

include!(concat!(env!("OUT_DIR"), "/console_assets.rs"));

/// State for the console routes.
#[derive(Clone)]
pub struct ConsoleState {
    pub app: SharedState,
    pub access: std::sync::Arc<kalgateway_admin::Access>,
}

pub fn router(state: ConsoleState) -> Router {
    Router::new()
        .route("/console", get(index))
        .route("/console/", get(index))
        .route("/console/{*path}", get(asset))
        .route("/admin/v1/status", get(status))
        .route("/admin/v1/metrics", get(metrics))
        .with_state(state)
}

async fn index() -> Response {
    asset_response("index.html").unwrap_or_else(not_built)
}

async fn asset(Path(path): Path<String>) -> Response {
    match asset_response(&path) {
        Some(response) => response,
        // A client-side route: hand back the page and let the console route it.
        None if !path.contains('.') => index().await,
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// One embedded file, looked up by exact name, so no path can escape the bundle.
fn asset_response(name: &str) -> Option<Response> {
    let (_, bytes) = CONSOLE_ASSETS.iter().find(|(asset, _)| *asset == name)?;
    // Vite fingerprints the files under assets/, so they can be kept forever.
    let cache = if name.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-store"
    };
    Some(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type(name))
            .header(header::CACHE_CONTROL, cache)
            .body(Body::from(*bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    )
}

fn not_built() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "The console is not built into this binary. Run npm run build in the console directory and build the gateway again.",
    )
        .into_response()
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The loaded configuration, behind the admin token.
async fn status(State(state): State<ConsoleState>, headers: HeaderMap) -> Response {
    let Some(identity) = state.access.identify(&headers) else {
        return unauthorized();
    };
    let mut status = status_value(&state.app).await;
    status["identity"] = json!(identity);
    if let Some(monitor) = &state.app.monitor {
        status["monitoring"] = monitor.features();
    }
    Json(status).into_response()
}

/// The Prometheus text, available to authenticated control identities.
async fn metrics(State(state): State<ConsoleState>, headers: HeaderMap) -> Response {
    if state.access.identify(&headers).is_none() {
        return unauthorized();
    }
    (
        [(
            header::CONTENT_TYPE,
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
        )],
        state.app.metrics.encode_text(),
    )
        .into_response()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": { "code": "unauthorized", "message": "invalid admin token" },
        })),
    )
        .into_response()
}
