//! The A2A gateway: the JSON-RPC binding at /a2a/{agent}, and the agent's card
//! at /a2a/{agent}/.well-known/agent-card.json.
//!
//! The card the gateway serves is the agent's own card with the endpoint
//! rewritten to the gateway, so a client that discovers the agent through the
//! gateway calls the gateway and the gateway's caller key, access list and
//! request limit apply. Only JSON-RPC interfaces are kept: an interface the
//! gateway cannot relay would let a client reach the agent around it. A
//! signature over the card covers the endpoint it names, so signatures are
//! dropped rather than served broken.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use kalgateway_runtime::{CallerKey, ResolvedA2aAgent, Runtime};
use serde_json::{json, Value};
use tracing::Instrument;

use crate::relay;
use crate::{authenticate, ApiError, ProxyState};

/// JSON-RPC: the request could not be parsed.
const PARSE_ERROR: i64 = -32700;
/// JSON-RPC: the body is not a request the binding can carry.
const INVALID_REQUEST: i64 = -32600;

pub(crate) async fn rpc(
    State(state): State<Arc<ProxyState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let span = tracing::info_span!(
        "kalgateway.a2a",
        agent = %name,
        method = tracing::field::Empty,
        caller_id = tracing::field::Empty,
        status = tracing::field::Empty,
    );
    let response = rpc_inner(&state, &name, &headers, body)
        .instrument(span.clone())
        .await;
    let status = response.status().as_u16();
    span.record("status", status);
    relay::count(&state, "a2a", &name, status);
    response
}

pub(crate) async fn card(
    State(state): State<Arc<ProxyState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let span = tracing::info_span!(
        "kalgateway.a2a_card",
        agent = %name,
        caller_id = tracing::field::Empty,
        status = tracing::field::Empty,
    );
    let response = card_inner(&state, &name, &headers)
        .instrument(span.clone())
        .await;
    let status = response.status().as_u16();
    span.record("status", status);
    relay::count(&state, "a2a_card", &name, status);
    response
}

async fn rpc_inner(state: &ProxyState, name: &str, headers: &HeaderMap, body: Bytes) -> Response {
    let span = tracing::Span::current();
    let runtime = state.runtime.load();
    let (caller, agent) = match resolve(state, &runtime, name, headers).await {
        Ok(found) => found,
        Err(err) => return err.into_response(),
    };
    span.record("caller_id", caller.id.as_str());

    // The gateway reads the call only far enough to name it. What it says is
    // the agent's business.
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
    let method = payload.get("method").and_then(Value::as_str);
    span.record("method", method.unwrap_or_default());
    if method.is_none() || !payload.is_object() {
        return jsonrpc(
            StatusCode::BAD_REQUEST,
            payload.get("id").cloned().unwrap_or(Value::Null),
            INVALID_REQUEST,
            "Invalid Request: a JSON-RPC object with a method is required",
        );
    }

    let request_headers = match upstream_headers(headers, agent) {
        Ok(headers) => headers,
        Err(err) => return err.into_response(),
    };
    match relay::send(
        &state.client,
        reqwest::Method::POST,
        &agent.url,
        request_headers,
        Some(body),
        agent.timeout,
    )
    .await
    {
        Ok(upstream) => relay::relay(upstream),
        Err(err) => err.into_response(),
    }
}

async fn card_inner(state: &ProxyState, name: &str, headers: &HeaderMap) -> Response {
    let span = tracing::Span::current();
    let runtime = state.runtime.load();
    let (caller, agent) = match resolve(state, &runtime, name, headers).await {
        Ok(found) => found,
        Err(err) => return err.into_response(),
    };
    span.record("caller_id", caller.id.as_str());

    let endpoint = match gateway_url(headers, name) {
        Ok(url) => url,
        Err(err) => return err.into_response(),
    };
    let mut request_headers = relay::static_headers(&agent.headers);
    request_headers.push((header::ACCEPT, HeaderValue::from_static("application/json")));
    match relay::upstream_authorization(agent.auth_token_env.as_deref()) {
        Ok(Some(pair)) => request_headers.push(pair),
        Ok(None) => {}
        Err(err) => return err.into_response(),
    }

    let upstream = match relay::send(
        &state.client,
        reqwest::Method::GET,
        &agent.card_url,
        request_headers,
        None,
        agent.timeout,
    )
    .await
    {
        Ok(upstream) => upstream,
        Err(err) => return err.into_response(),
    };
    let status = upstream.status();
    if !status.is_success() {
        return ApiError::bad_gateway(format!(
            "the agent's card could not be read: the agent answered {}",
            status.as_u16()
        ))
        .into_response();
    }
    let raw = match relay::collect(upstream, agent.timeout, state.max_response_bytes).await {
        Ok(raw) => raw,
        Err(err) => return err.into_response(),
    };
    let mut card: Value = match serde_json::from_slice(&raw) {
        Ok(value) => value,
        Err(err) => {
            return ApiError::bad_gateway(format!("the agent's card is not valid JSON: {err}"))
                .into_response()
        }
    };
    if let Err(reason) = rewrite_card(&mut card, &endpoint) {
        return ApiError::bad_gateway(format!("the agent's card cannot be served: {reason}"))
            .into_response();
    }

    let body = serde_json::to_vec(&card).unwrap_or_else(|_| b"{}".to_vec());
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json"),
            // The card is fetched per request, so a stored copy is never right.
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from(body),
    )
        .into_response()
}

async fn resolve<'a>(
    state: &ProxyState,
    runtime: &'a Runtime,
    name: &str,
    headers: &HeaderMap,
) -> Result<(&'a CallerKey, &'a ResolvedA2aAgent), ApiError> {
    let caller = authenticate(runtime, headers)?;
    let agent = runtime
        .a2a_agent(name)
        .ok_or_else(|| ApiError::gateway_not_found("A2A agent", name))?;
    if !caller.allows_a2a_agent(name) {
        return Err(ApiError::gateway_forbidden(format!(
            "this key is not allowed to use the A2A agent {name}"
        )));
    }
    relay::check_limits(state, caller, &format!("a2a:{name}")).await?;
    Ok((caller, agent))
}

fn upstream_headers(
    headers: &HeaderMap,
    agent: &ResolvedA2aAgent,
) -> Result<Vec<(HeaderName, HeaderValue)>, ApiError> {
    let mut forwarded = relay::forward_request_headers(headers);
    forwarded.extend(relay::static_headers(&agent.headers));
    if let Some(pair) = relay::upstream_authorization(agent.auth_token_env.as_deref())? {
        forwarded.push(pair);
    }
    Ok(forwarded)
}

fn jsonrpc(status: StatusCode, id: Value, code: i64, message: &str) -> Response {
    let body = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
    let raw = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        Body::from(raw),
    )
        .into_response()
}

/// The gateway's own endpoint for an agent, as a client should call it.
///
/// A proxy in front of the gateway is expected to set X-Forwarded-Proto and
/// X-Forwarded-Host; behind TLS the card would otherwise name an http URL.
fn gateway_url(headers: &HeaderMap, agent: &str) -> Result<String, ApiError> {
    let first = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
    };
    let scheme = first("x-forwarded-proto")
        .filter(|value| matches!(*value, "http" | "https"))
        .unwrap_or("http");
    let host = first("x-forwarded-host")
        .or_else(|| first(header::HOST.as_str()))
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 255
                && value.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '[' | ']' | '_')
                })
        })
        .ok_or_else(|| {
            ApiError::bad_request(
                "invalid_host",
                "the request does not carry a usable Host header",
            )
        })?;
    Ok(format!(
        "{scheme}://{host}/a2a/{}",
        relay::encode_segment(agent)
    ))
}

fn is_jsonrpc(binding: Option<&str>) -> bool {
    binding.is_some_and(|binding| binding.eq_ignore_ascii_case("JSONRPC"))
}

/// Point a card at the gateway.
///
/// Two card shapes exist. A 1.0 card lists supportedInterfaces, each with a
/// protocolBinding. A 0.3 card names one url, a preferredTransport and any
/// additionalInterfaces. Both are rewritten here; anything that is not a
/// JSON-RPC interface is dropped, and signatures go with the endpoint they
/// covered.
fn rewrite_card(card: &mut Value, endpoint: &str) -> Result<(), String> {
    let object = card
        .as_object_mut()
        .ok_or_else(|| "the card is not a JSON object".to_string())?;
    object.remove("signatures");

    if let Some(Value::Array(interfaces)) = object.get_mut("supportedInterfaces") {
        interfaces.retain_mut(|interface| {
            let keep = is_jsonrpc(interface.get("protocolBinding").and_then(Value::as_str));
            if keep {
                if let Some(entry) = interface.as_object_mut() {
                    entry.insert("url".to_string(), Value::String(endpoint.to_string()));
                }
            }
            keep
        });
        return if interfaces.is_empty() {
            Err("the card publishes no JSON-RPC interface".to_string())
        } else {
            Ok(())
        };
    }

    if object.contains_key("url") {
        object.insert("url".to_string(), Value::String(endpoint.to_string()));
        if let Some(Value::Array(extra)) = object.get_mut("additionalInterfaces") {
            extra.retain_mut(|interface| {
                let keep = is_jsonrpc(interface.get("transport").and_then(Value::as_str));
                if keep {
                    if let Some(entry) = interface.as_object_mut() {
                        entry.insert("url".to_string(), Value::String(endpoint.to_string()));
                    }
                }
                keep
            });
        }
        if object.contains_key("preferredTransport") {
            object.insert(
                "preferredTransport".to_string(),
                Value::String("JSONRPC".to_string()),
            );
        }
        return Ok(());
    }

    Err("the card names no endpoint".to_string())
}

#[cfg(test)]
mod tests {
    use super::{gateway_url, rewrite_card};
    use axum::http::{HeaderMap, HeaderName, HeaderValue};
    use serde_json::json;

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

    #[test]
    fn the_gateway_endpoint_comes_from_the_request() {
        assert_eq!(
            gateway_url(&headers(&[("host", "gateway.example:8000")]), "support").expect("url"),
            "http://gateway.example:8000/a2a/support"
        );
        assert_eq!(
            gateway_url(
                &headers(&[
                    ("host", "gateway.example"),
                    ("x-forwarded-proto", "https"),
                    ("x-forwarded-host", "ai.example"),
                ]),
                "my agent"
            )
            .expect("url"),
            "https://ai.example/a2a/my%20agent"
        );
        assert!(gateway_url(&headers(&[]), "support").is_err());
        assert!(gateway_url(&headers(&[("host", "bad host")]), "support").is_err());
        assert!(gateway_url(&headers(&[("host", "a/b")]), "support").is_err());
    }

    #[test]
    fn a_1_0_card_points_at_the_gateway_and_keeps_only_json_rpc() {
        let mut card = json!({
            "name": "Support",
            "description": "Answers support questions",
            "version": "1.2.0",
            "supportedInterfaces": [
                { "url": "https://agent.example/rpc", "protocolBinding": "JSONRPC", "protocolVersion": "1.0" },
                { "url": "https://agent.example:50051", "protocolBinding": "GRPC", "protocolVersion": "1.0" },
            ],
            "capabilities": { "streaming": true, "extendedAgentCard": false },
            "defaultInputModes": ["text/plain"],
            "defaultOutputModes": ["text/plain"],
            "skills": [],
            "signatures": [{ "protected": "x", "signature": "y" }],
        });
        rewrite_card(&mut card, "https://gateway.example/a2a/support").expect("rewrite");

        let interfaces = card["supportedInterfaces"].as_array().expect("interfaces");
        assert_eq!(interfaces.len(), 1, "the gRPC interface is dropped");
        assert_eq!(
            interfaces[0]["url"],
            json!("https://gateway.example/a2a/support")
        );
        assert_eq!(interfaces[0]["protocolBinding"], json!("JSONRPC"));
        assert_eq!(
            interfaces[0]["protocolVersion"],
            json!("1.0"),
            "the rest is kept"
        );
        assert!(
            card.get("signatures").is_none(),
            "a broken signature is not served"
        );
        assert_eq!(card["version"], json!("1.2.0"));
    }

    #[test]
    fn a_0_3_card_points_at_the_gateway() {
        let mut card = json!({
            "protocolVersion": "0.3.0",
            "name": "Support",
            "description": "Answers support questions",
            "url": "https://agent.example/rpc",
            "preferredTransport": "GRPC",
            "additionalInterfaces": [
                { "url": "https://agent.example/rpc", "transport": "JSONRPC" },
                { "url": "https://agent.example/rest", "transport": "HTTP+JSON" },
            ],
            "version": "1.2.0",
            "capabilities": {},
            "defaultInputModes": ["text/plain"],
            "defaultOutputModes": ["text/plain"],
            "skills": [],
        });
        rewrite_card(&mut card, "https://gateway.example/a2a/support").expect("rewrite");

        assert_eq!(card["url"], json!("https://gateway.example/a2a/support"));
        assert_eq!(card["preferredTransport"], json!("JSONRPC"));
        let extra = card["additionalInterfaces"].as_array().expect("interfaces");
        assert_eq!(extra.len(), 1);
        assert_eq!(
            extra[0]["url"],
            json!("https://gateway.example/a2a/support")
        );
        assert_eq!(
            card["protocolVersion"],
            json!("0.3.0"),
            "the agent's own version stays"
        );
    }

    #[test]
    fn a_card_the_gateway_cannot_relay_is_refused() {
        let mut no_jsonrpc = json!({
            "supportedInterfaces": [
                { "url": "https://agent.example:50051", "protocolBinding": "GRPC" },
            ],
        });
        assert!(rewrite_card(&mut no_jsonrpc, "https://gateway.example/a2a/x").is_err());

        let mut no_endpoint = json!({ "name": "Support" });
        assert!(rewrite_card(&mut no_endpoint, "https://gateway.example/a2a/x").is_err());

        let mut not_an_object = json!(["nope"]);
        assert!(rewrite_card(&mut not_an_object, "https://gateway.example/a2a/x").is_err());
    }
}
