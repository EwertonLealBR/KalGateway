//! The MCP gateway: one endpoint per configured server, at /mcp/{server}.
//!
//! The gateway relays the client's JSON-RPC message and the server's answer as
//! they are, so the protocol revision the client speaks is the revision the
//! server sees. What the gateway adds is the caller key, the per-key access
//! list, the request limit, the browser-origin check and, when a server names
//! an allowlist of tools, a filter on tools/list and a refusal of any other
//! tools/call.
//!
//! A refusal by policy answers with HTTP 200 and a JSON-RPC error, the way a
//! server answers for a tool it does not have. A client cannot tell a tool the
//! gateway withholds from a tool the server never had, and no client retries.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use kalgateway_runtime::{CallerKey, ResolvedMcpServer, Runtime};
use serde_json::{json, Value};
use tracing::Instrument;

use crate::relay;
use crate::{authenticate, ApiError, ProxyState};

/// The prefix and suffix that mark a header value the client base64-encoded
/// because it could not travel as a plain header value.
const ENCODED_PREFIX: &str = "=?base64?";
const ENCODED_SUFFIX: &str = "?=";

/// JSON-RPC: the request could not be parsed.
const PARSE_ERROR: i64 = -32700;
/// JSON-RPC: invalid parameters, which is also how a server answers for a tool
/// it does not have.
const INVALID_PARAMS: i64 = -32602;
/// MCP: a header that mirrors the body disagrees with it.
const HEADER_MISMATCH: i64 = -32020;

pub(crate) async fn post(
    State(state): State<Arc<ProxyState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let span = tracing::info_span!(
        "kalgateway.mcp",
        server = %name,
        method = tracing::field::Empty,
        caller_id = tracing::field::Empty,
        status = tracing::field::Empty,
    );
    let response = post_inner(&state, &name, &headers, body)
        .instrument(span.clone())
        .await;
    let status = response.status().as_u16();
    span.record("status", status);
    relay::count(&state, "mcp", &name, status);
    response
}

/// The standalone stream and the session teardown a pre-2026 client uses.
pub(crate) async fn get(
    State(state): State<Arc<ProxyState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    session_request(&state, &name, &headers, reqwest::Method::GET).await
}

pub(crate) async fn delete(
    State(state): State<Arc<ProxyState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    session_request(&state, &name, &headers, reqwest::Method::DELETE).await
}

async fn session_request(
    state: &ProxyState,
    name: &str,
    headers: &HeaderMap,
    method: reqwest::Method,
) -> Response {
    let span = tracing::info_span!(
        "kalgateway.mcp",
        server = %name,
        method = %method.as_str(),
        caller_id = tracing::field::Empty,
        status = tracing::field::Empty,
    );
    let response = async {
        let runtime = state.runtime.load();
        let (caller, server) = match resolve(state, &runtime, name, headers).await {
            Ok(found) => found,
            Err(err) => return err.into_response(),
        };
        tracing::Span::current().record("caller_id", caller.id.as_str());
        let request_headers = match upstream_headers(headers, server) {
            Ok(headers) => headers,
            Err(err) => return err.into_response(),
        };
        match relay::send(
            &state.client,
            method,
            &server.url,
            request_headers,
            None,
            server.timeout,
        )
        .await
        {
            Ok(upstream) => relay::relay(upstream),
            Err(err) => err.into_response(),
        }
    }
    .instrument(span.clone())
    .await;
    let status = response.status().as_u16();
    span.record("status", status);
    relay::count(state, "mcp", name, status);
    response
}

async fn post_inner(state: &ProxyState, name: &str, headers: &HeaderMap, body: Bytes) -> Response {
    let span = tracing::Span::current();
    let runtime = state.runtime.load();
    let (caller, server) = match resolve(state, &runtime, name, headers).await {
        Ok(found) => found,
        Err(err) => return err.into_response(),
    };
    span.record("caller_id", caller.id.as_str());

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(err) => {
            return jsonrpc(
                StatusCode::BAD_REQUEST,
                Value::Null,
                PARSE_ERROR,
                &format!("Parse error: {err}"),
            )
        }
    };
    span.record("method", first_method(&payload).unwrap_or_default());

    // A header that mirrors the body is only useful if it agrees with it, and
    // the gateway enforces its policy on the body.
    if let Some(detail) = header_mismatch(headers, &payload) {
        return jsonrpc(
            StatusCode::BAD_REQUEST,
            id_of(&payload),
            HEADER_MISMATCH,
            &format!("Header mismatch: {detail}"),
        );
    }
    if let Some(allowed) = &server.allowed_tools {
        if let Some(response) = refuse_tools(&payload, allowed) {
            return response;
        }
    }

    let request_headers = match upstream_headers(headers, server) {
        Ok(headers) => headers,
        Err(err) => return err.into_response(),
    };
    let upstream = match relay::send(
        &state.client,
        reqwest::Method::POST,
        &server.url,
        request_headers,
        Some(body),
        server.timeout,
    )
    .await
    {
        Ok(upstream) => upstream,
        Err(err) => return err.into_response(),
    };

    // Only a listing has to be read before the client sees it. Everything else
    // is relayed as it arrives.
    let allowed = server
        .allowed_tools
        .as_ref()
        .filter(|_| mentions(&payload, "tools/list"));
    match allowed {
        None => relay::relay(upstream),
        Some(allowed) => {
            filter_listing(upstream, allowed, server.timeout, state.max_response_bytes).await
        }
    }
}

/// The caller and the server a request names, once the key, the access list,
/// the browser origin and the request limit have been checked.
async fn resolve<'a>(
    state: &ProxyState,
    runtime: &'a Runtime,
    name: &str,
    headers: &HeaderMap,
) -> Result<(&'a CallerKey, &'a ResolvedMcpServer), ApiError> {
    let caller = authenticate(runtime, headers)?;
    let server = runtime
        .mcp_server(name)
        .ok_or_else(|| ApiError::gateway_not_found("MCP server", name))?;
    if !caller.allows_mcp_server(name) {
        return Err(ApiError::gateway_forbidden(format!(
            "this key is not allowed to use the MCP server {name}"
        )));
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let allowed = origin
            .to_str()
            .ok()
            .is_some_and(|value| server.allowed_origins.contains(value));
        if !allowed {
            tracing::warn!(server = name, "refused a request from a browser origin");
            return Err(ApiError::gateway_forbidden(
                "this origin is not allowed to reach this MCP server",
            ));
        }
    }
    relay::check_limits(state, caller, &format!("mcp:{name}")).await?;
    Ok((caller, server))
}

/// The headers an upstream call carries: the client's, the spec's, and the
/// gateway's own credential for the server.
fn upstream_headers(
    headers: &HeaderMap,
    server: &ResolvedMcpServer,
) -> Result<Vec<(HeaderName, HeaderValue)>, ApiError> {
    let mut forwarded = relay::forward_request_headers(headers);
    forwarded.extend(relay::static_headers(&server.headers));
    if let Some(pair) = relay::upstream_authorization(server.auth_token_env.as_deref())? {
        forwarded.push(pair);
    }
    Ok(forwarded)
}

/// The messages in a body: one, or the members of a batch a pre-2025-11-25
/// client may still send.
fn messages(payload: &Value) -> Vec<&Value> {
    match payload {
        Value::Array(items) => items.iter().collect(),
        other => vec![other],
    }
}

fn first_method(payload: &Value) -> Option<&str> {
    messages(payload)
        .first()
        .and_then(|message| message.get("method"))
        .and_then(Value::as_str)
}

fn mentions(payload: &Value, method: &str) -> bool {
    messages(payload)
        .iter()
        .any(|message| message.get("method").and_then(Value::as_str) == Some(method))
}

fn id_of(payload: &Value) -> Value {
    messages(payload)
        .first()
        .and_then(|message| message.get("id"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn error_object(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let raw = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        Body::from(raw),
    )
        .into_response()
}

fn jsonrpc(status: StatusCode, id: Value, code: i64, message: &str) -> Response {
    json_response(status, &error_object(id, code, message))
}

/// A mirrored header value as the server will read it.
fn mirror_value(raw: &str) -> Option<String> {
    let encoded = raw
        .strip_prefix(ENCODED_PREFIX)
        .and_then(|rest| rest.strip_suffix(ENCODED_SUFFIX));
    let Some(encoded) = encoded else {
        return Some(raw.to_string());
    };
    let bytes = STANDARD
        .decode(encoded)
        .or_else(|_| STANDARD_NO_PAD.decode(encoded))
        .or_else(|_| URL_SAFE.decode(encoded))
        .or_else(|_| URL_SAFE_NO_PAD.decode(encoded))
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// What disagrees between the headers that mirror the body and the body itself.
///
/// A header that is absent is left alone: a client from before the headers
/// existed does not send them, and the gateway does not invent them.
fn header_mismatch(headers: &HeaderMap, payload: &Value) -> Option<String> {
    if payload.is_array() {
        return None;
    }
    let mirrored = [
        ("mcp-method", payload.get("method")),
        (
            "mcp-name",
            payload
                .pointer("/params/name")
                .or_else(|| payload.pointer("/params/uri")),
        ),
    ];
    for (name, body_value) in mirrored {
        let Some(raw) = headers.get(name).and_then(|value| value.to_str().ok()) else {
            continue;
        };
        let Some(decoded) = mirror_value(raw) else {
            return Some(format!("the {name} header could not be decoded"));
        };
        let expected = body_value.and_then(Value::as_str).unwrap_or_default();
        if decoded != expected {
            return Some(format!(
                "{name} header value '{decoded}' does not match body value '{expected}'"
            ));
        }
    }
    None
}

/// Refuse a call to a tool the server does not allow, before it reaches the
/// upstream. None when every call in the body is allowed.
fn refuse_tools(payload: &Value, allowed: &HashSet<String>) -> Option<Response> {
    let mut errors = Vec::new();
    for message in messages(payload) {
        if message.get("method").and_then(Value::as_str) != Some("tools/call") {
            continue;
        }
        let name = message
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if allowed.contains(name) {
            continue;
        }
        tracing::info!(tool = name, "refused a tool call that is not allowed");
        errors.push(error_object(
            message.get("id").cloned().unwrap_or(Value::Null),
            INVALID_PARAMS,
            &format!("Unknown tool: {name}"),
        ));
    }
    if errors.is_empty() {
        return None;
    }
    let body = if payload.is_array() {
        Value::Array(errors)
    } else {
        errors.remove(0)
    };
    Some(json_response(StatusCode::OK, &body))
}

/// Drop the tools a server does not allow from a listing. True when anything
/// was dropped.
fn filter_tools(value: &mut Value, allowed: &HashSet<String>) -> bool {
    match value {
        // Every message is filtered: stopping at the first change would leave
        // a tool behind in a later one.
        Value::Array(items) => {
            let mut changed = false;
            for item in items.iter_mut() {
                changed |= filter_tools(item, allowed);
            }
            changed
        }
        Value::Object(map) => {
            let Some(Value::Array(tools)) = map
                .get_mut("result")
                .and_then(|result| result.get_mut("tools"))
            else {
                return false;
            };
            let before = tools.len();
            tools.retain(|tool| {
                tool.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| allowed.contains(name))
            });
            tools.len() != before
        }
        _ => false,
    }
}

fn filter_json(raw: Bytes, allowed: &HashSet<String>) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&raw) else {
        return raw;
    };
    if !filter_tools(&mut value, allowed) {
        return raw;
    }
    Bytes::from(serde_json::to_vec(&value).unwrap_or_else(|_| raw.to_vec()))
}

/// Rewrite the data payloads of an event stream, keeping every other line as
/// it was. A frame that cannot be read as JSON is passed through untouched.
fn filter_sse(raw: Bytes, allowed: &HashSet<String>) -> Bytes {
    let Ok(text) = std::str::from_utf8(&raw) else {
        return raw;
    };
    let mut out = String::with_capacity(text.len());
    let mut frame: Vec<&str> = Vec::new();
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']).is_empty() {
            flush_frame(&mut frame, &mut out, &mut changed, allowed);
            out.push_str(line);
        } else {
            frame.push(line);
        }
    }
    flush_frame(&mut frame, &mut out, &mut changed, allowed);
    if changed {
        Bytes::from(out)
    } else {
        raw
    }
}

/// Write one event out, with its data payload replaced when it listed a tool
/// that is not allowed.
fn flush_frame(
    frame: &mut Vec<&str>,
    out: &mut String,
    changed: &mut bool,
    allowed: &HashSet<String>,
) {
    if frame.is_empty() {
        return;
    }
    let payload = frame
        .iter()
        .filter_map(|line| {
            line.trim_end_matches(['\r', '\n'])
                .strip_prefix("data:")
                .map(|rest| rest.strip_prefix(' ').unwrap_or(rest).to_string())
        })
        .collect::<Vec<_>>()
        .join("\n");
    let replacement = serde_json::from_str::<Value>(&payload)
        .ok()
        .and_then(|mut value| {
            filter_tools(&mut value, allowed)
                .then(|| serde_json::to_string(&value).ok())
                .flatten()
        });
    let mut wrote = false;
    for line in frame.iter() {
        if line.trim_end_matches(['\r', '\n']).starts_with("data:") {
            match &replacement {
                Some(rewritten) if !wrote => {
                    out.push_str("data: ");
                    out.push_str(rewritten);
                    out.push('\n');
                    wrote = true;
                }
                // The other data lines of the frame are folded into that one.
                Some(_) => {}
                None => out.push_str(line),
            }
        } else {
            out.push_str(line);
        }
    }
    if replacement.is_some() {
        *changed = true;
    }
    frame.clear();
}

/// Read a whole listing and take out the tools the server does not allow.
async fn filter_listing(
    upstream: reqwest::Response,
    allowed: &HashSet<String>,
    timeout: Duration,
    limit: usize,
) -> Response {
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers = relay::relay_response_headers(upstream.headers());
    let is_stream = headers.iter().any(|(name, value)| {
        name == header::CONTENT_TYPE
            && value
                .to_str()
                .is_ok_and(|value| value.to_ascii_lowercase().starts_with("text/event-stream"))
    });
    let raw = match relay::collect(upstream, timeout, limit).await {
        Ok(raw) => raw,
        Err(err) => return err.into_response(),
    };
    let body = if is_stream {
        filter_sse(raw, allowed)
    } else {
        filter_json(raw, allowed)
    };
    relay::respond(status, headers, Body::from(body))
}

#[cfg(test)]
mod tests {
    use super::{
        filter_json, filter_sse, header_mismatch, mirror_value, refuse_tools, HEADER_MISMATCH,
        INVALID_PARAMS,
    };
    use axum::body::Bytes;
    use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
    use serde_json::{json, Value};
    use std::collections::HashSet;

    fn allowed(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).expect("name"),
                HeaderValue::from_str(value).expect("value"),
            );
        }
        headers
    }

    async fn body(response: axum::response::Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("json")
    }

    #[test]
    fn a_mirrored_header_is_read_as_the_server_would_read_it() {
        assert_eq!(mirror_value("tools/call"), Some("tools/call".into()));
        assert_eq!(
            mirror_value("=?base64?dG9vbHMvY2FsbA==?="),
            Some("tools/call".into())
        );
        assert_eq!(mirror_value("=?base64?not base64?="), None);
    }

    #[test]
    fn headers_that_disagree_with_the_body_are_a_mismatch() {
        let call = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "search", "arguments": {} },
        });

        assert!(
            header_mismatch(&headers(&[]), &call).is_none(),
            "absent headers are fine"
        );
        assert!(header_mismatch(
            &headers(&[("mcp-method", "tools/call"), ("mcp-name", "search")]),
            &call
        )
        .is_none());
        assert!(
            header_mismatch(&headers(&[("Mcp-Name", "=?base64?c2VhcmNo?=")]), &call).is_none(),
            "header names are case-insensitive and encoded values are decoded"
        );

        let method = header_mismatch(&headers(&[("mcp-method", "tools/list")]), &call)
            .expect("method mismatch");
        assert!(method.contains("mcp-method"), "{method}");
        let name = header_mismatch(&headers(&[("mcp-name", "delete_everything")]), &call)
            .expect("name mismatch");
        assert!(name.contains("delete_everything"), "{name}");
        assert!(header_mismatch(&headers(&[("mcp-name", "search")]), &json!([call])).is_none());
    }

    #[tokio::test]
    async fn a_call_to_a_tool_that_is_not_allowed_is_refused_like_an_unknown_tool() {
        let allowed = allowed(&["search"]);
        let refused = json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "delete_everything" },
        });
        let response = refuse_tools(&refused, &allowed).expect("refused");
        assert_eq!(response.status(), StatusCode::OK);
        let value = body(response).await;
        assert_eq!(value["id"], json!(7));
        assert_eq!(value["error"]["code"], json!(INVALID_PARAMS));
        assert_eq!(
            value["error"]["message"],
            json!("Unknown tool: delete_everything")
        );

        let permitted = json!({
            "jsonrpc": "2.0", "id": 8, "method": "tools/call",
            "params": { "name": "search" },
        });
        assert!(refuse_tools(&permitted, &allowed).is_none());
        assert!(refuse_tools(
            &json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/list" }),
            &allowed
        )
        .is_none());
    }

    #[tokio::test]
    async fn a_batch_is_refused_as_a_whole_when_one_call_is_not_allowed() {
        let allowed = allowed(&["search"]);
        let batch = json!([
            { "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "search" } },
            { "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "rm" } },
        ]);
        let value = body(refuse_tools(&batch, &allowed).expect("refused")).await;
        let errors = value.as_array().expect("array of errors");
        assert_eq!(errors.len(), 1, "only the refused call is answered");
        assert_eq!(errors[0]["id"], json!(2));
    }

    #[test]
    fn a_listing_loses_the_tools_that_are_not_allowed() {
        let raw = Bytes::from(
            json!({
                "jsonrpc": "2.0", "id": 1,
                "result": {
                    "resultType": "complete",
                    "tools": [
                        { "name": "search", "inputSchema": { "type": "object" } },
                        { "name": "delete_everything", "inputSchema": { "type": "object" } },
                    ],
                    "ttlMs": 0,
                    "cacheScope": "public",
                },
            })
            .to_string(),
        );
        let filtered = filter_json(raw.clone(), &allowed(&["search"]));
        let value: Value = serde_json::from_slice(&filtered).expect("json");
        let tools = value["result"]["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], json!("search"));
        assert_eq!(value["result"]["ttlMs"], json!(0), "the rest is kept");

        let untouched = filter_json(raw, &allowed(&["search", "delete_everything"]));
        assert!(String::from_utf8_lossy(&untouched).contains("delete_everything"));
    }

    #[test]
    fn a_streamed_listing_is_rewritten_frame_by_frame() {
        let raw = Bytes::from(concat!(
            ": keep-alive\n",
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[{\"name\":\"search\"},{\"name\":\"rm\"}]}}\n",
            "\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"search\"}]}}\n",
            "\n",
            "data: not json\n",
            "\n",
        ));
        let text =
            String::from_utf8(filter_sse(raw, &allowed(&["search"])).to_vec()).expect("utf8");
        assert!(text.starts_with(": keep-alive\n"), "{text}");
        assert!(text.contains("event: message\n"), "{text}");
        assert!(!text.contains("\"rm\""), "{text}");
        assert!(text.contains("\"search\""), "{text}");
        assert!(
            text.contains("data: not json\n"),
            "an unreadable frame is passed through"
        );
        assert_eq!(text.matches("\n\n").count(), 3, "frame boundaries are kept");
    }

    #[test]
    fn a_stream_nothing_was_dropped_from_is_relayed_byte_for_byte() {
        let raw =
            Bytes::from("event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n");
        assert_eq!(filter_sse(raw.clone(), &allowed(&["search"])), raw);
    }

    #[test]
    fn the_header_mismatch_code_is_the_one_the_specification_names() {
        assert_eq!(HEADER_MISMATCH, -32020);
    }
}
