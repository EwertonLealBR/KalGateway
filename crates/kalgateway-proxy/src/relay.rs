//! What the MCP and A2A gateways share.
//!
//! Both relay a client's request to a configured upstream and stream the
//! answer back without buffering it, so a server-sent event stream reaches the
//! client as it is produced and closing the client's stream cancels the call.
//! What the gateway adds is the caller key, the per-key access list, the
//! request limit and its own credential for the upstream.

use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use kalgateway_limits::Decision;
use kalgateway_obs::GatewayLabels;
use kalgateway_runtime::CallerKey;

use crate::{now_secs, ApiError, ProxyState};

/// Headers that describe one hop and say nothing about the message.
const HOP_BY_HOP: [&str; 10] = [
    "connection",
    "content-length",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Headers the gateway decides on itself. The caller's Authorization is the
/// caller key and never reaches the upstream; the caller's Origin was checked
/// here and would only make the upstream refuse the request; a caller's
/// cookies are not the upstream's business.
const GATEWAY_OWNED: [&str; 3] = ["authorization", "origin", "cookie"];

fn dropped(name: &str) -> bool {
    HOP_BY_HOP.contains(&name) || GATEWAY_OWNED.contains(&name)
}

/// The client's headers, minus what describes this hop or belongs to the gateway.
pub(crate) fn forward_request_headers(headers: &HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    headers
        .iter()
        .filter(|(name, _)| !dropped(name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Static headers from a spec, as header pairs. A pair that cannot be a header
/// was refused when the spec was validated, so it is skipped rather than
/// failing a call.
pub(crate) fn static_headers(
    headers: &std::collections::BTreeMap<String, String>,
) -> Vec<(HeaderName, HeaderValue)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            HeaderName::try_from(name.as_str())
                .ok()
                .zip(HeaderValue::from_str(value).ok())
        })
        .collect()
}

/// The upstream's response headers, minus what describes this hop.
pub(crate) fn relay_response_headers(
    headers: &reqwest::header::HeaderMap,
) -> Vec<(HeaderName, HeaderValue)> {
    headers
        .iter()
        .filter(|(name, _)| !HOP_BY_HOP.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// The bearer token for an upstream, read from the environment when the call
/// is made. A variable that is not set refuses the call: a gateway that cannot
/// authenticate to the upstream must not call it anyway.
pub(crate) fn upstream_token(env: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(name) = env else {
        return Ok(None);
    };
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(Some(value)),
        _ => Err(ApiError::bad_gateway(format!(
            "the environment variable {name} is not set, so the upstream credential is not available"
        ))),
    }
}

/// The Authorization header for an upstream, when it has a credential.
pub(crate) fn upstream_authorization(
    env: Option<&str>,
) -> Result<Option<(HeaderName, HeaderValue)>, ApiError> {
    let Some(token) = upstream_token(env)? else {
        return Ok(None);
    };
    HeaderValue::from_str(&format!("Bearer {token}"))
        .map(|value| Some((axum::http::header::AUTHORIZATION, value)))
        .map_err(|_| {
            ApiError::bad_gateway("the upstream credential is not usable as a header value")
        })
}

/// Send one request and wait for the upstream to start answering.
///
/// The deadline covers the wait for response headers only. Once a stream has
/// begun it is relayed for as long as the upstream keeps it open.
pub(crate) async fn send(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: Option<Bytes>,
    timeout: Duration,
) -> Result<reqwest::Response, ApiError> {
    let mut request = client.request(method, url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request.body(body);
    }
    match tokio::time::timeout(timeout, request.send()).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(err)) => Err(ApiError::bad_gateway(format!(
            "the upstream could not be reached: {err}"
        ))),
        Err(_) => Err(ApiError::bad_gateway(format!(
            "the upstream did not start answering within {} ms",
            timeout.as_millis()
        ))),
    }
}

/// Relay an upstream answer as it arrives: status, headers and a body that is
/// never collected. Dropping the response body closes the upstream stream,
/// which is how a client that goes away cancels the call.
pub(crate) fn relay(upstream: reqwest::Response) -> Response {
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers = relay_response_headers(upstream.headers());
    respond(status, headers, Body::from_stream(upstream.bytes_stream()))
}

/// A response with these headers and this body.
pub(crate) fn respond(
    status: StatusCode,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: Body,
) -> Response {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    crate::build(builder.body(body))
}

/// Read a whole upstream answer, within a deadline. Only used where the
/// gateway has to look at the answer before the client does.
pub(crate) async fn collect(
    upstream: reqwest::Response,
    timeout: Duration,
    limit: usize,
) -> Result<Bytes, ApiError> {
    match tokio::time::timeout(timeout, crate::read_response(upstream, limit)).await {
        Ok(Ok(raw)) => Ok(raw),
        Ok(Err(err)) => Err(err),
        Err(_) => Err(ApiError::bad_gateway(format!(
            "the upstream did not finish answering within {} ms",
            timeout.as_millis()
        ))),
    }
}

/// Enforce the caller key's request limit for one named subject.
pub(crate) async fn check_limits(
    state: &ProxyState,
    caller: &CallerKey,
    subject: &str,
) -> Result<(), ApiError> {
    let Some(limits) = caller.limits else {
        return Ok(());
    };
    let now = now_secs();
    let decision = if state.persistent_limits {
        use kalgateway_store::WindowDecision;
        match state
            .store
            .check_window(
                &caller.id,
                subject,
                (now / 60) as i64,
                limits.requests_per_minute,
                limits.tokens_per_minute,
            )
            .await
        {
            Ok(WindowDecision::Allow) => Decision::Allow,
            Ok(reason) => Decision::Reject {
                reason: if reason == WindowDecision::Requests {
                    kalgateway_limits::Rejection::Requests
                } else {
                    kalgateway_limits::Rejection::Tokens
                },
                retry_after_secs: 60 - now % 60,
            },
            Err(error) => {
                tracing::error!(%error,"persistent rate check failed");
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "server_error",
                    "limits_unavailable",
                    "cannot check the shared rate window".into(),
                ));
            }
        }
    } else {
        state.limiter.check(&caller.id, subject, &limits, now)
    };
    if let Decision::Reject {
        reason,
        retry_after_secs,
    } = decision
    {
        state.metrics.rate_limited.inc();
        return Err(ApiError::rate_limited(reason, retry_after_secs));
    }
    Ok(())
}

/// Count one gateway call.
pub(crate) fn count(state: &ProxyState, surface: &'static str, name: &str, status: u16) {
    state
        .metrics
        .gateway_requests
        .get_or_create(&GatewayLabels {
            surface,
            name: name.to_string(),
            status: status.to_string(),
        })
        .inc();
}

/// One percent-encoded path segment, for a name that came out of a URL.
pub(crate) fn encode_segment(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{encode_segment, forward_request_headers};
    use axum::http::{HeaderMap, HeaderName, HeaderValue};

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).expect("name"),
                HeaderValue::from_str(value).expect("value"),
            );
        }
        headers
    }

    #[test]
    fn the_callers_credential_and_origin_do_not_reach_the_upstream() {
        let forwarded = forward_request_headers(&headers(&[
            ("authorization", "Bearer ki_caller"),
            ("origin", "https://app.example"),
            ("cookie", "session=1"),
            ("host", "gateway.example"),
            ("content-length", "12"),
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "tools/call"),
            ("accept", "application/json, text/event-stream"),
            ("a2a-version", "1.0"),
        ]));
        let names: Vec<&str> = forwarded.iter().map(|(name, _)| name.as_str()).collect();
        assert!(!names.contains(&"authorization"), "{names:?}");
        assert!(!names.contains(&"origin"), "{names:?}");
        assert!(!names.contains(&"cookie"), "{names:?}");
        assert!(!names.contains(&"host"), "{names:?}");
        assert!(!names.contains(&"content-length"), "{names:?}");
        assert!(names.contains(&"mcp-protocol-version"), "{names:?}");
        assert!(names.contains(&"mcp-method"), "{names:?}");
        assert!(names.contains(&"accept"), "{names:?}");
        assert!(names.contains(&"a2a-version"), "{names:?}");
    }

    #[test]
    fn a_name_is_encoded_for_a_url_path() {
        assert_eq!(encode_segment("search"), "search");
        assert_eq!(encode_segment("my server"), "my%20server");
        assert_eq!(encode_segment("a/b?c#d"), "a%2Fb%3Fc%23d");
        assert_eq!(encode_segment("caf\u{e9}"), "caf%C3%A9");
    }
}
