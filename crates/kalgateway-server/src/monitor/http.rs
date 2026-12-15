//! Stateless Streamable HTTP MCP, with a credential separate from the admin API.
use super::{minute, utc, SharedState};
use axum::{
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use kalgateway_admin::{bearer_matches, Access, Role};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

const PROTOCOLS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

pub(crate) fn routes(state: SharedState, admin: Arc<Access>) -> Router {
    let Some(m) = &state.monitor else {
        return Router::new();
    };
    let mut routes = Router::new();
    if m.scope_token.is_some() {
        routes = routes.route("/scope/mcp", post(mcp).get(mcp));
    }
    if m.config.enabled {
        routes = routes.route("/admin/v1/watch/{id}/{action}", post(action));
    }
    routes
        .route("/admin/v1/monitor", get(dashboard))
        .with_state((state, admin))
}

#[derive(Deserialize)]
struct Params {
    window_minutes: Option<u64>,
}

async fn dashboard(
    State((state, admin)): State<(SharedState, Arc<Access>)>,
    headers: HeaderMap,
    Query(q): Query<Params>,
) -> Response {
    if admin.identify(&headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let m = state.monitor.as_ref().unwrap();
    let width = q.window_minutes.unwrap_or(m.config.window_minutes);
    if !matches!(width, 5 | 15 | 60) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let summary = m.summary(&state);
    let data = m.data.lock().unwrap();
    let trends = data.history.compare(
        minute(),
        width,
        m.config.min_requests,
        state.usage.is_some(),
    );
    let result = json!({"summary":summary,"trends":trends,"features":m.features(),
        "incidents":data.watch.incidents,"explanations_requested":data.calls,
        "rules":if m.config.enabled {m.config.rules.as_slice()} else {&[]},
        "min_requests":m.config.min_requests,"breaches":m.config.breaches,"recoveries":m.config.recoveries});
    ([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response()
}

async fn action(
    State((state, admin)): State<(SharedState, Arc<Access>)>,
    headers: HeaderMap,
    Path((id, action)): Path<(String, String)>,
) -> StatusCode {
    let Some(identity) = admin.identify(&headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    if identity.role == Role::Viewer {
        return StatusCode::FORBIDDEN;
    }
    tracing::info!(actor=%identity.name,incident=%id,%action,"Watch action requested");
    let mut data = state.monitor.as_ref().unwrap().data.lock().unwrap();
    if data.watch.action(&id, &action) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}

fn tools() -> Value {
    let list=[
        ("gateway_summary","Get node readiness, active revision, capacity, usage recording and sampling freshness."),
        ("gateway_trends","Compare the last 5, 15 or 60 complete minutes with the preceding window. Latencies are histogram upper bounds in ms."),
        ("gateway_changes","List recent configuration changes in the two adjacent windows without names, actors or resource IDs."),
    ];
    let entries: Vec<_> = list
        .into_iter()
        .map(|(name, description)| {
            let properties = if name == "gateway_summary" {
                json!({})
            } else {
                json!({
                    "window_minutes":{"type":"integer","enum":[5,15,60],"default":5}
                })
            };
            json!({"name":name,"description":description,"inputSchema":{"type":"object",
            "properties":properties,"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false}})
        })
        .collect();
    json!({"tools":entries})
}

async fn changes(state: &SharedState, end: i64, width: u64) -> Option<Value> {
    let start = end - 2 * width as i64;
    let revision = state.store.revision().await.ok()?;
    let changes = state
        .store
        .changes_since(revision.saturating_sub(100), 100)
        .await
        .ok()?;
    let truncated = revision > 100
        && changes.first().is_some_and(|c| {
            c.at.parse::<jiff::Timestamp>()
                .is_ok_and(|at| at.as_second() >= start * 60)
        });
    let rows: Vec<_> = changes
        .into_iter()
        .filter_map(|c| {
            let at = c.at.parse::<jiff::Timestamp>().ok()?;
            (start*60..end*60).contains(&at.as_second()).then(||json!({
            "revision":c.revision,"kind":c.kind.as_str(),"op":c.op.as_str(),"at":at.to_string()
        }))
        })
        .collect();
    Some(
        json!({"start":utc(start),"boundary":utc(end-width as i64),"end":utc(end),
        "possibly_truncated":truncated,"changes":rows}),
    )
}

async fn mcp(State((state, _)): State<(SharedState, Arc<Access>)>, req: Request) -> Response {
    let m = state.monitor.as_ref().unwrap();
    let headers = req.headers();
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !bearer_matches(headers, m.scope_token.as_deref().unwrap()) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    if req.method() != axum::http::Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response();
    }
    if headers
        .get("mcp-protocol-version")
        .is_some_and(|v| !PROTOCOLS.iter().any(|p| v == p))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap()
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let Ok(body) = to_bytes(req.into_body(), 16384).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        return rpc_error(&Value::Null, -32700, "Parse error");
    };
    let id = &msg["id"];
    if msg["jsonrpc"] != "2.0"
        || !msg["method"].is_string()
        || (msg.get("id").is_some() && !id.is_number() && !id.is_string())
    {
        return rpc_error(&Value::Null, -32600, "Invalid request");
    }
    if msg.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let params = &msg["params"];
    let result = match msg["method"].as_str().unwrap() {
        "initialize" => {
            let requested = params["protocolVersion"].as_str().unwrap_or("");
            let version = if PROTOCOLS.contains(&requested) {
                requested
            } else {
                PROTOCOLS[0]
            };
            json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"kalgateway-scope","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        "tools/list" => tools(),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let empty = json!({});
            let args = params.get("arguments").unwrap_or(&empty);
            let width = args.get("window_minutes").map_or(Some(5), Value::as_u64);
            let Some(width @ (5 | 15 | 60)) = width else {
                return rpc_error(id, -32602, "Expected 5, 15 or 60 minutes");
            };
            if !args.as_object().is_some_and(|obj| {
                obj.keys()
                    .all(|k| k == "window_minutes" && name != "gateway_summary")
            }) {
                return rpc_error(id, -32602, "Invalid tool arguments");
            }
            let end = minute();
            let value = match name {
                "gateway_summary" => Some(m.summary(&state)),
                "gateway_trends" => Some(json!(m.data.lock().unwrap().history.compare(
                    end,
                    width,
                    m.config.min_requests,
                    state.usage.is_some()
                ))),
                "gateway_changes" => tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    changes(&state, end, width),
                )
                .await
                .ok()
                .flatten(),
                _ => return rpc_error(id, -32602, "Unknown tool"),
            };
            match value {
                Some(v) => {
                    json!({"content":[{"type":"text","text":v.to_string()}],"structuredContent":v,"isError":false})
                }
                None => {
                    json!({"content":[{"type":"text","text":"Change history unavailable"}],"isError":true})
                }
            }
        }
        _ => return rpc_error(id, -32601, "Method not found"),
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"jsonrpc":"2.0","id":id,"result":result})),
    )
        .into_response()
}
