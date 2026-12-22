//! The client-facing proxy surface.
//!
//! Handlers authenticate the caller, resolve the requested name against the
//! in-memory runtime (a model, or a routing model that fans out to several),
//! enforce the key's limits, hand the request to a provider adapter and relay
//! the upstream response. Usage is captured on the way through and queued for
//! the store. Budgeted calls reserve funds synchronously before dispatch.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use kalgateway_cache::{Cache, Entry, Retention};
use kalgateway_core::{
    new_id, now_rfc3339, CacheScope, GuardrailAction, GuardrailMode, PluginOnError, Pricing,
    Provider,
};
use kalgateway_crypto::sha256_hex;
use kalgateway_guard::{
    prose, prose_pointers, set_prose, CompiledGuardrail, Decision as GuardDecision, Direction,
};
use kalgateway_limits::{Limiter, Rejection};
use kalgateway_obs::{GuardrailLabels, GuardrailPluginLabels, Metrics, RequestLabels, TokenLabels};
use kalgateway_plugins::{Outcome, MAX_TEXT_BYTES};
use kalgateway_provider::{adapter_for, Endpoint, Target, UpstreamBody, UpstreamError};
use kalgateway_router::{is_retryable, Router as TargetRouter};
use kalgateway_runtime::{CachePolicy, CallerKey, GuardrailPolicy, Runtime, RuntimeHandle};
use kalgateway_usage::{tap_with_cancellation as tap_usage, TokenUsage, UsageEvent, UsageRecorder};
use serde_json::{json, Value};
use tracing::Instrument;

mod a2a;
pub mod access;
mod batch;
mod budget;
mod endpoints;
mod mcp;
mod relay;
pub mod upstream;
mod wire;

pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Tells the client whether the answer came from the cache.
const CACHE_HEADER: &str = "x-kalgateway-cache";

/// The scope a policy with `global` sharing stores its answers under.
const GLOBAL_SCOPE: &str = "global";

/// State shared by the proxy handlers.
pub struct ProxyState {
    pub upstreams: Arc<upstream::Upstreams>,
    pub access: Arc<access::AccessLog>,
    pub store: Arc<dyn kalgateway_store::KalStore>,
    pub max_body_bytes: usize,
    pub max_response_bytes: usize,
    pub persistent_limits: bool,
    pub runtime: RuntimeHandle,
    pub client: reqwest::Client,
    pub clients: Arc<std::collections::BTreeMap<String, reqwest::Client>>,
    pub metrics: Arc<Metrics>,
    /// Target order and cooldowns for routing models.
    pub router: Arc<TargetRouter>,
    /// Per-key request and token windows.
    pub limiter: Arc<Limiter>,
    /// None when usage recording is switched off.
    pub usage: Option<Arc<UsageRecorder>>,
    /// Answers kept for models that name a cache policy.
    pub cache: Arc<Cache>,
}

impl ProxyState {
    fn provider_client(&self, key: &str) -> &reqwest::Client {
        self.clients.get(key).unwrap_or(&self.client)
    }
}

pub fn router(state: Arc<ProxyState>) -> Router {
    router_with_body_limit(state, MAX_BODY_BYTES)
}

/// Only expose the caller-authenticated playground endpoints on the console origin.
pub fn playground_router(state: Arc<ProxyState>, max_bytes: usize) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/models", get(models))
        .layer(DefaultBodyLimit::max(max_bytes))
        .with_state(state)
}

pub fn router_with_body_limit(state: Arc<ProxyState>, max_bytes: usize) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/completions", post(completions))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/messages", post(messages))
        .route("/v1/models", get(models))
        .merge(endpoints::routes())
        .merge(batch::routes())
        .route(
            "/mcp/{server}",
            post(mcp::post).get(mcp::get).delete(mcp::delete),
        )
        .route("/a2a/{agent}", post(a2a::rpc))
        .route("/a2a/{agent}/.well-known/agent-card.json", get(a2a::card))
        .layer(DefaultBodyLimit::max(max_bytes))
        .with_state(state)
}

/// An error rendered in the OpenAI error shape.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    kind: &'static str,
    code: &'static str,
    message: String,
    retry_after: Option<u64>,
}

impl ApiError {
    pub(crate) fn new(
        status: StatusCode,
        kind: &'static str,
        code: &'static str,
        message: String,
    ) -> Self {
        Self {
            status,
            kind,
            code,
            message,
            retry_after: None,
        }
    }

    fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
            message.into(),
        )
    }

    fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            code,
            message.into(),
        )
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "model_not_found",
            message.into(),
        )
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "invalid_request_error",
            "model_not_allowed",
            message.into(),
        )
    }

    fn guardrail_blocked(policy: &str, rule: &str) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "invalid_request_error",
            "guardrail_blocked",
            format!("blocked by guardrail {policy} (rule {rule})"),
        )
    }

    /// A gateway resource the request names does not exist.
    pub(crate) fn gateway_not_found(what: &str, name: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "not_found",
            format!("the {what} {name} does not exist"),
        )
    }

    /// The key may not reach what the request names.
    pub(crate) fn gateway_forbidden(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "permission_error",
            "not_allowed",
            message.into(),
        )
    }

    fn not_implemented(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::NOT_IMPLEMENTED,
            "server_error",
            "not_implemented",
            message.into(),
        )
    }

    fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            "server_error",
            "upstream_error",
            message.into(),
        )
    }

    fn rate_limited(reason: Rejection, retry_after_secs: u64) -> Self {
        let message = match reason {
            Rejection::Requests => "request rate limit reached for this key",
            Rejection::Tokens => "token rate limit reached for this key",
        };
        let mut error = Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "rate_limit_exceeded",
            message.to_string(),
        );
        error.retry_after = Some(retry_after_secs);
        error
    }
}

fn with_retry_after(response: &mut Response, retry_after: Option<u64>) {
    if let Some(seconds) = retry_after {
        response.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from_str(&seconds.to_string()).expect("seconds are digits"),
        );
    }
}

/// An error rendered in the Anthropic error shape.
#[derive(Debug)]
pub struct MessagesError(ApiError);

impl IntoResponse for MessagesError {
    fn into_response(self) -> Response {
        let error = self.0;
        let kind = match error.status {
            StatusCode::BAD_REQUEST => "invalid_request_error",
            StatusCode::UNAUTHORIZED => "authentication_error",
            StatusCode::FORBIDDEN => "permission_error",
            StatusCode::NOT_FOUND => "not_found_error",
            StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
            _ => "api_error",
        };
        let body = json!({
            "type": "error",
            "error": { "type": kind, "message": error.message },
        });
        let mut response = (error.status, Json(body)).into_response();
        with_retry_after(&mut response, error.retry_after);
        response
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({
            "error": {
                "message": self.message,
                "type": self.kind,
                "param": Value::Null,
                "code": self.code,
            }
        });
        let mut response = (self.status, Json(body)).into_response();
        with_retry_after(&mut response, self.retry_after);
        response
    }
}

/// Bearer token from the Authorization header, scheme matched case-insensitively.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

pub(crate) fn authenticate<'a>(
    runtime: &'a Runtime,
    headers: &HeaderMap,
) -> Result<&'a CallerKey, ApiError> {
    let token = bearer_token(headers).ok_or_else(|| {
        ApiError::unauthorized("missing bearer token in the Authorization header")
    })?;
    runtime
        .caller_key(&sha256_hex(token))
        .ok_or_else(|| ApiError::unauthorized("invalid API key"))
}

/// Anthropic clients send the key in x-api-key; a bearer token also works.
fn messages_token(headers: &HeaderMap) -> Option<&str> {
    if let Some(value) = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
    {
        let value = value.trim();
        if !value.is_empty() {
            return Some(value);
        }
    }
    bearer_token(headers)
}

fn authenticate_messages<'a>(
    runtime: &'a Runtime,
    headers: &HeaderMap,
) -> Result<&'a CallerKey, ApiError> {
    let token = messages_token(headers).ok_or_else(|| {
        ApiError::unauthorized("missing API key in the x-api-key or Authorization header")
    })?;
    runtime
        .caller_key(&sha256_hex(token))
        .ok_or_else(|| ApiError::unauthorized("invalid API key"))
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

fn count(state: &ProxyState, endpoint: &'static str, status: u16) {
    state
        .metrics
        .requests
        .get_or_create(&RequestLabels {
            endpoint,
            status: status.to_string(),
        })
        .inc();
}

/// Which wire shape the client speaks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    OpenAi,
    Anthropic,
}

impl Shape {
    fn as_str(self) -> &'static str {
        match self {
            Shape::OpenAi => "openai",
            Shape::Anthropic => "anthropic",
        }
    }
}

async fn chat_completions(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    forward(
        &state,
        headers,
        body,
        Endpoint::ChatCompletions,
        Shape::OpenAi,
        "chat_completions",
    )
    .await
}

async fn completions(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    forward(
        &state,
        headers,
        body,
        Endpoint::Completions,
        Shape::OpenAi,
        "completions",
    )
    .await
}

async fn embeddings(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    forward(
        &state,
        headers,
        body,
        Endpoint::Embeddings,
        Shape::OpenAi,
        "embeddings",
    )
    .await
}

/// The Anthropic Messages endpoint, for clients that speak that shape.
async fn messages(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, MessagesError> {
    forward(
        &state,
        headers,
        body,
        Endpoint::ChatCompletions,
        Shape::Anthropic,
        "messages",
    )
    .await
    .map_err(MessagesError)
}

async fn forward(
    state: &ProxyState,
    headers: HeaderMap,
    body: Bytes,
    endpoint: Endpoint,
    shape: Shape,
    label: &'static str,
) -> Result<Response, ApiError> {
    let span = tracing::info_span!(
        "kalgateway.request",
        endpoint = label,
        shape = shape.as_str(),
        client_model = tracing::field::Empty,
        caller_id = tracing::field::Empty,
        target_model = tracing::field::Empty,
        status = tracing::field::Empty,
        input_tokens = tracing::field::Empty,
        output_tokens = tracing::field::Empty,
        cost_micros = tracing::field::Empty,
    );
    let outcome = forward_inner(state, headers, body, endpoint, shape, label)
        .instrument(span.clone())
        .await;
    let status = match &outcome {
        Ok(response) => response.status().as_u16(),
        Err(err) => err.status.as_u16(),
    };
    span.record("status", status);
    count(state, label, status);
    outcome
}

/// What one request needs to know about itself for usage accounting.
#[derive(Clone)]
struct RequestContext {
    local_tokens: bool,
    shared_tokens: Option<Arc<dyn kalgateway_store::KalStore>>,
    request_id: String,
    caller_id: String,
    /// The name the client asked for: a model or a routing model.
    client_model: String,
    started: Instant,
    /// The trace span for this request; usage lands on it once it is known.
    span: tracing::Span,
}

/// The target that answered, or the last one tried.
#[derive(Clone)]
struct Attempt {
    permit: Option<Arc<upstream::Permit>>,
    lease: Option<Arc<kalgateway_router::Lease>>,
    target_model: String,
    provider: Provider,
    upstream_model: String,
    pricing: Option<Pricing>,
    reservation: Option<budget::Reservation>,
    guardrails: Vec<Arc<GuardrailPolicy>>,
    /// What the client sent, after the input guardrails: the context an
    /// output engine reads beside an answer.
    prompt: String,
}

async fn forward_inner(
    state: &ProxyState,
    headers: HeaderMap,
    body: Bytes,
    endpoint: Endpoint,
    shape: Shape,
    label: &'static str,
) -> Result<Response, ApiError> {
    let runtime = state.runtime.load();
    let span = tracing::Span::current();
    let caller = match shape {
        Shape::OpenAi => authenticate(&runtime, &headers)?,
        Shape::Anthropic => authenticate_messages(&runtime, &headers)?,
    };
    span.record("caller_id", caller.id.as_str());

    let fast = if shape == Shape::OpenAi && !runtime.budgets.contains_key(&caller.id) {
        wire::prepare(&body, &runtime)
    } else {
        None
    };
    let (payload, name, wire, raw_stream) = if let Some((name, bytes, stream)) = fast {
        (Value::Null, name, Some(bytes), stream)
    } else {
        let payload: Value = serde_json::from_slice(&body).map_err(|err| {
            ApiError::bad_request(
                "invalid_json",
                format!("request body is not valid JSON: {err}"),
            )
        })?;
        drop(body);
        let name = payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| ApiError::bad_request("missing_model", "the model field is required"))?;

        (payload, name, None, false)
    };

    span.record("client_model", name.as_str());

    if runtime.route(&name).is_none() && !runtime.models.contains_key(&name) {
        return Err(ApiError::not_found(format!(
            "the model {name} does not exist"
        )));
    }
    if !caller.allows(&name) {
        return Err(ApiError::forbidden(format!(
            "this key is not allowed to use {name}"
        )));
    }

    relay::check_limits(state, caller, &name).await?;
    let stream = raw_stream
        || endpoint == Endpoint::GeminiStream
        || payload
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(matches!(
                endpoint,
                Endpoint::OllamaChat | Endpoint::OllamaGenerate
            ));
    let meter_tokens = caller.limits.is_some_and(|l| l.tokens_per_minute.is_some());
    let context = RequestContext {
        local_tokens: meter_tokens && !state.persistent_limits,
        shared_tokens: (state.persistent_limits && meter_tokens).then(|| state.store.clone()),
        request_id: new_id(),
        caller_id: caller.id.clone(),
        client_model: name,
        started: Instant::now(),
        span,
    };

    let (answer, attempt, plan) = dispatch(
        state, &runtime, &context, endpoint, shape, label, payload, stream, wire,
    )
    .await?;
    let mut response = respond(state, answer, &attempt, &context, plan).await?;
    if let Ok(id) = HeaderValue::from_str(&context.request_id) {
        response.headers_mut().insert("x-kalgateway-request-id", id);
    }
    Ok(response)
}

/// Try targets in order until one answers with something the client can use.
#[allow(clippy::too_many_arguments)]
async fn dispatch(
    state: &ProxyState,
    runtime: &Runtime,
    context: &RequestContext,
    endpoint: Endpoint,
    shape: Shape,
    label: &'static str,
    mut payload: Value,
    stream: bool,
    mut wire: Option<Bytes>,
) -> Result<(Answer, Attempt, Option<CachePlan>), ApiError> {
    use std::borrow::Cow;
    let route = runtime.route(&context.client_model);
    let (candidates, retries, cooldown) = match route {
        Some(route) => (
            Cow::<[String]>::Owned(state.router.plan(route)),
            route.retries,
            route.cooldown,
        ),
        None => (
            Cow::Borrowed(std::slice::from_ref(&context.client_model)),
            0,
            Duration::ZERO,
        ),
    };
    let attempts = (retries as usize + 1).min(candidates.len());
    let mut last_error: Option<ApiError> = None;

    for (index, candidate) in candidates.iter().take(attempts).enumerate() {
        let Some((model, key)) = runtime.resolve(candidate) else {
            continue;
        };
        let adapter = adapter_for(key.provider);
        if !adapter.supports(endpoint) {
            return Err(ApiError::not_implemented(format!(
                "{} does not support the {} endpoint yet",
                key.provider,
                endpoint.label()
            )));
        }

        if (stream || endpoint == Endpoint::Speech) && checks_output(&model.guardrails) {
            return Err(stream_refused());
        }
        let mut attempt = Attempt {
            lease: None,
            permit: None,
            target_model: candidate.clone(),
            provider: key.provider,
            upstream_model: model.upstream_model.clone(),
            pricing: model.pricing,
            reservation: None,
            guardrails: model.guardrails.clone(),
            prompt: String::new(),
        };
        // Retain the original only for retries. Each target applies its own
        // input policies, and the last attempt can reuse the parsed request.
        let more_attempts = index + 1 < attempts;
        let body = if more_attempts {
            payload.clone()
        } else {
            payload.take()
        };
        let mut payload = if attempt.guardrails.is_empty() {
            body
        } else {
            guard_input(state, &attempt, context, body).await?
        };
        if attempt
            .guardrails
            .iter()
            .any(|policy| !policy.plugins.is_empty())
        {
            attempt.prompt = prompt_context(&payload);
        }

        let cache = match endpoint {
            Endpoint::Images | Endpoint::Speech | Endpoint::Responses => None,
            _ => model.cache,
        };
        let plan = cache_plan(runtime, context, label, &payload, stream, cache);
        if let Some(plan) = &plan {
            if let Some(entry) = state.cache.get(&plan.key, Instant::now()) {
                state.metrics.cache_hits.inc();
                state
                    .access
                    .log(&context.client_model, &attempt.target_model, 200, true);
                context.span.record("target_model", candidate.as_str());
                return Ok((Answer::Cached(entry), attempt, Some(plan.clone())));
            }
            state.metrics.cache_misses.inc();
        }

        attempt.permit = match state.upstreams.acquire(&model.provider_key).await {
            Ok(permit) => permit,
            Err(error) if more_attempts => {
                state.metrics.failovers.inc();
                last_error = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        };
        if let Some(budgets) = runtime.budgets.get(&context.caller_id) {
            attempt.reservation = budget::reserve(
                state,
                budgets,
                endpoint,
                &mut payload,
                model.pricing,
                stream && shape == Shape::OpenAi,
            )
            .await?;
        }
        let target = Target {
            provider: key.provider,
            base_url: key.base_url.clone(),
            secret: key.secret.clone(),
            headers: key.headers.clone(),
            upstream_model: model.upstream_model.clone(),
            client_model: context.client_model.clone(),
            max_response_bytes: state.max_response_bytes,
        };

        let attempt_span = tracing::info_span!(
            "kalgateway.upstream",
            target_model = %candidate,
            provider = key.provider.as_str(),
            upstream_model = %model.upstream_model,
            upstream_status = tracing::field::Empty,
            error = tracing::field::Empty,
        );
        let strategy = route.map(|r| r.strategy);
        if strategy == Some(kalgateway_core::RoutingStrategy::Capacity) {
            attempt.lease = Some(state.router.begin(candidate));
        }
        let started = Instant::now();
        let client = state.provider_client(&model.provider_key);
        let result = (async {
            match shape {
                Shape::Anthropic => {
                    adapter
                        .send_anthropic(client, &target, endpoint, &payload, stream)
                        .await
                }
                Shape::OpenAi => {
                    if let Some(bytes) = wire.take() {
                        return kalgateway_provider::send_openai(
                            client, &target, endpoint, bytes, stream,
                        )
                        .await;
                    }
                    if let Some(object) = payload.as_object_mut() {
                        object.insert(
                            "model".to_string(),
                            Value::String(model.upstream_model.clone()),
                        );
                    }
                    adapter
                        .send(client, &target, endpoint, &payload, stream)
                        .await
                }
            }
        })
        .instrument(attempt_span.clone())
        .await;

        match result {
            Ok(body) => {
                let status = body.status();
                if let Some(slot) = &attempt.permit {
                    slot.observe(status);
                }
                if (400..500).contains(&status) {
                    if let Some(hold) = attempt.reservation.take() {
                        hold.refund().await;
                    }
                }
                attempt_span.record("upstream_status", status);
                if is_retryable(status) {
                    if strategy.is_some() {
                        state.router.report_failure(candidate, cooldown);
                    }
                    if more_attempts {
                        state.metrics.failovers.inc();
                        tracing::warn!(
                            model = %candidate,
                            status,
                            "target failed; moving on to the next one"
                        );
                        continue;
                    }
                } else {
                    if strategy == Some(kalgateway_core::RoutingStrategy::Latency) && status < 400 {
                        state.router.observe_latency(candidate, started.elapsed());
                    }
                    if strategy.is_some() {
                        state.router.report_success(candidate);
                    }
                }
                state
                    .access
                    .log(&context.client_model, &attempt.target_model, status, false);
                context.span.record("target_model", candidate.as_str());
                return Ok((Answer::Upstream(body), attempt, plan));
            }
            Err(err) => {
                let api = match err {
                    // A request we cannot translate is the caller's mistake, not the upstream's.
                    UpstreamError::Translate(message) => {
                        ApiError::bad_request("invalid_request", message)
                    }
                    other => upstream_read_error(other),
                };
                attempt_span.record("error", api.message.as_str());
                context.span.record("target_model", candidate.as_str());
                if api.status == StatusCode::BAD_REQUEST {
                    return Err(api);
                }
                if let Some(slot) = &attempt.permit {
                    slot.observe(502);
                }
                if strategy.is_some() {
                    state.router.report_failure(candidate, cooldown);
                }
                if more_attempts {
                    state.metrics.failovers.inc();
                    tracing::warn!(
                        model = %candidate,
                        error = %api.message,
                        "target failed; moving on to the next one"
                    );
                    last_error = Some(api);
                    continue;
                }
                record(
                    state,
                    &attempt,
                    context,
                    "error",
                    None,
                    Some(api.message.clone()),
                )
                .await;
                return Err(api);
            }
        }
    }

    Err(last_error
        .unwrap_or_else(|| ApiError::bad_gateway("no usable target for this request".to_string())))
}

fn checks_output(policies: &[Arc<GuardrailPolicy>]) -> bool {
    policies
        .iter()
        .any(|p| p.rules.checks_output() || !p.plugins.is_empty())
}

fn stream_refused() -> ApiError {
    ApiError::bad_request(
        "stream_requires_buffering",
        "output guardrails require a buffered text response. Set stream to false",
    )
}

/// Turn what an adapter returned into the client response, capturing usage.
async fn respond(
    state: &ProxyState,
    answer: Answer,
    attempt: &Attempt,
    context: &RequestContext,
    plan: Option<CachePlan>,
) -> Result<Response, ApiError> {
    let body = match answer {
        Answer::Upstream(body) => body,
        Answer::Cached(entry) => return cached(state, attempt, entry).await,
    };
    match body {
        UpstreamBody::Passthrough(upstream) => {
            let status = upstream.status().as_u16();
            let content_type = upstream
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            let mime = content_type
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let is_stream =
                mime.starts_with("text/event-stream") || mime.starts_with("application/x-ndjson");

            if checks_output(&attempt.guardrails) && (is_stream || mime.starts_with("audio/")) {
                return Err(stream_refused());
            }
            let mut builder = Response::builder()
                .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY));
            if let Some(value) = content_type.clone() {
                builder = builder.header(header::CONTENT_TYPE, value);
            }

            if mime.starts_with("audio/") {
                let lease = (attempt.lease.clone(), attempt.permit.clone());
                record(state, attempt, context, &status.to_string(), None, None).await;
                return Ok(build(builder.body(Body::from_stream(
                    upstream.bytes_stream().inspect(move |_| {
                        let _ = &lease;
                    }),
                ))));
            }
            if is_stream {
                let tapped = tap_usage(
                    upstream.bytes_stream(),
                    finisher(state, attempt, context, status),
                );
                Ok(build(builder.body(Body::from_stream(tapped))))
            } else {
                let raw = read_response(upstream, state.max_response_bytes).await?;
                let usage = TokenUsage::from_body(&raw);
                add_shared_tokens(context, usage).await;
                if let Some(hold) = &attempt.reservation {
                    hold.settle(usage).await;
                }
                record(state, attempt, context, &status.to_string(), usage, None).await;
                store(state, plan.as_ref(), status, content_type, &raw);
                let raw = guard_output(state, attempt, &raw).await?;
                Ok(mark(
                    build(builder.body(Body::from(raw))),
                    plan.is_some(),
                    false,
                ))
            }
        }
        UpstreamBody::Translated {
            status,
            content_type,
            stream,
        } => {
            let builder = Response::builder()
                .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY))
                .header(header::CONTENT_TYPE, content_type);

            if content_type == "text/event-stream" {
                if checks_output(&attempt.guardrails) {
                    return Err(stream_refused());
                }
                let tapped = tap_usage(stream, finisher(state, attempt, context, status));
                Ok(build(builder.body(Body::from_stream(tapped))))
            } else {
                let raw = kalgateway_provider::collect_body(stream, state.max_response_bytes)
                    .await
                    .map_err(upstream_read_error)?;
                let usage = TokenUsage::from_body(&raw);
                add_shared_tokens(context, usage).await;
                if let Some(hold) = &attempt.reservation {
                    hold.settle(usage).await;
                }
                record(state, attempt, context, &status.to_string(), usage, None).await;
                store(
                    state,
                    plan.as_ref(),
                    status,
                    Some(content_type.to_string()),
                    &raw,
                );
                let raw = guard_output(state, attempt, &raw).await?;
                Ok(mark(
                    build(builder.body(Body::from(raw))),
                    plan.is_some(),
                    false,
                ))
            }
        }
    }
}

/// What a target answered: a live upstream response, or a stored one.
enum Answer {
    Upstream(UpstreamBody),
    Cached(Entry),
}

/// Where a call's answer is kept, when its model caches.
#[derive(Clone)]
struct CachePlan {
    key: String,
    policy: CachePolicy,
}

/// The cache slot for a call, if it can be cached at all.
///
/// A stream is relayed as it arrives, so there is nothing to store or replay.
/// A routing model may answer from a different target each time, so nothing
/// it answers can be looked up by the name the client asked for.
fn cache_plan(
    runtime: &Runtime,
    context: &RequestContext,
    label: &'static str,
    payload: &Value,
    stream: bool,
    policy: Option<CachePolicy>,
) -> Option<CachePlan> {
    if policy.is_none() || stream || runtime.route(&context.client_model).is_some() {
        return None;
    }
    let policy = policy?;
    let scope = match policy.scope {
        CacheScope::Caller => context.caller_id.as_str(),
        CacheScope::Global => GLOBAL_SCOPE,
    };
    Some(CachePlan {
        key: Cache::key(scope, label, &context.client_model, payload),
        policy,
    })
}

/// Answer from a stored body. Output guardrails still run: what is stored is
/// what the upstream said, before any rule looked at it.
async fn cached(state: &ProxyState, attempt: &Attempt, entry: Entry) -> Result<Response, ApiError> {
    let body = guard_output(state, attempt, &entry.body).await?;
    let mut builder =
        Response::builder().status(StatusCode::from_u16(entry.status).unwrap_or(StatusCode::OK));
    if !entry.content_type.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, entry.content_type);
    }
    Ok(mark(build(builder.body(Body::from(body))), true, true))
}

/// Keep a successful answer for later. Anything but a 200 is left uncached.
fn store(
    state: &ProxyState,
    plan: Option<&CachePlan>,
    status: u16,
    content_type: Option<String>,
    raw: &Bytes,
) {
    let Some(plan) = plan else {
        return;
    };
    if status != 200 {
        return;
    }
    state.cache.insert(
        plan.key.clone(),
        status,
        content_type.unwrap_or_default(),
        raw.clone(),
        Retention {
            ttl: plan.policy.ttl,
            max_entries: plan.policy.max_entries,
        },
        Instant::now(),
    );
}

/// Tell the client whether the answer came from the cache.
fn mark(mut response: Response, cacheable: bool, hit: bool) -> Response {
    if cacheable {
        response.headers_mut().insert(
            CACHE_HEADER,
            HeaderValue::from_static(if hit { "hit" } else { "miss" }),
        );
    }
    response
}

/// Apply the input guardrails of the target model. A blocked request never
/// reaches the upstream and is recorded like any other refused call.
async fn guard_input(
    state: &ProxyState,
    attempt: &Attempt,
    context: &RequestContext,
    mut body: Value,
) -> Result<Value, ApiError> {
    for policy in &attempt.guardrails {
        let decision = policy.rules.apply(Direction::Input, &body);
        report_hits(state, &policy.rules, Direction::Input, &decision);
        if let Some(hit) = decision.blocked_by {
            let error = ApiError::guardrail_blocked(policy.rules.name(), &hit.rule);
            record(
                state,
                attempt,
                context,
                "403",
                None,
                Some(error.message.clone()),
            )
            .await;
            return Err(error);
        }
        if let Some(rewritten) = decision.body {
            body = rewritten;
        }
        if policy.plugins.is_empty() {
            continue;
        }
        if let Err(error) = run_plugins(state, policy, Direction::Input, &mut body, None).await {
            record(
                state,
                attempt,
                context,
                "403",
                None,
                Some(error.message.clone()),
            )
            .await;
            return Err(error);
        }
    }
    Ok(body)
}

/// Apply output guardrails only to inspectable JSON. Streaming was checked at dispatch.
async fn guard_output(
    state: &ProxyState,
    attempt: &Attempt,
    raw: &Bytes,
) -> Result<Bytes, ApiError> {
    if attempt.guardrails.is_empty() {
        return Ok(raw.clone());
    }
    let Ok(mut body) = serde_json::from_slice::<Value>(raw) else {
        if checks_output(&attempt.guardrails) {
            return Err(ApiError::bad_gateway(
                "output guardrails require a JSON response",
            ));
        }
        return Ok(raw.clone());
    };
    let mut changed = false;
    for policy in &attempt.guardrails {
        let decision = policy.rules.apply(Direction::Output, &body);
        report_hits(state, &policy.rules, Direction::Output, &decision);
        if let Some(hit) = decision.blocked_by {
            return Err(ApiError::guardrail_blocked(policy.rules.name(), &hit.rule));
        }
        if let Some(rewritten) = decision.body {
            body = rewritten;
            changed = true;
        }
        if policy.plugins.is_empty() {
            continue;
        }
        let prompt = attempt.prompt.as_str();
        if run_plugins(state, policy, Direction::Output, &mut body, Some(prompt)).await? {
            changed = true;
        }
    }
    if !changed {
        return Ok(raw.clone());
    }
    Ok(Bytes::from(
        serde_json::to_vec(&body).unwrap_or_else(|_| raw.to_vec()),
    ))
}

/// Ask every engine of one guardrail about every prose string of a body.
///
/// A refusal stops the call. A rewrite replaces exactly the string that was
/// inspected, so the next engine sees what the previous one returned. An
/// engine that cannot answer follows its own on_error policy; in monitor mode
/// nothing is refused or rewritten and every answer is only reported.
async fn run_plugins(
    state: &ProxyState,
    policy: &GuardrailPolicy,
    direction: Direction,
    body: &mut Value,
    prompt: Option<&str>,
) -> Result<bool, ApiError> {
    let monitor = policy.rules.mode() == GuardrailMode::Monitor;
    let name = policy.rules.name();
    let mut changed = false;
    for plugin in &policy.plugins {
        for pointer in prose_pointers(direction, body) {
            let Some(text) = body
                .pointer(&pointer)
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            match plugin.inspect(direction, &text, prompt).await {
                Ok(Outcome::Clean) => report_plugin(state, name, plugin.name(), direction, "clean"),
                Ok(Outcome::Rewritten {
                    text: new_text,
                    reason,
                }) => {
                    report_plugin(state, name, plugin.name(), direction, "rewritten");
                    tracing::info!(
                        policy = name,
                        plugin = plugin.name(),
                        direction = direction.as_str(),
                        reason = %reason,
                        "guardrail plugin rewrote text"
                    );
                    if !monitor && new_text != text && set_prose(body, &pointer, &new_text) {
                        changed = true;
                    }
                }
                Ok(Outcome::Blocked { reason }) => {
                    report_plugin(state, name, plugin.name(), direction, "blocked");
                    tracing::info!(
                        policy = name,
                        plugin = plugin.name(),
                        direction = direction.as_str(),
                        reason = %reason,
                        "guardrail plugin refused text"
                    );
                    if !monitor {
                        return Err(ApiError::guardrail_blocked(
                            name,
                            &format!("{}: {reason}", plugin.name()),
                        ));
                    }
                }
                Err(err) => {
                    report_plugin(state, name, plugin.name(), direction, "error");
                    tracing::warn!(
                        policy = name,
                        plugin = plugin.name(),
                        direction = direction.as_str(),
                        error = %err,
                        "guardrail plugin could not answer"
                    );
                    if !monitor && plugin.on_error() == PluginOnError::Block {
                        return Err(ApiError::guardrail_blocked(
                            name,
                            &format!("{}: {err}", plugin.name()),
                        ));
                    }
                }
            }
        }
    }
    Ok(changed)
}

/// What the client sent, joined into one string: the context an output engine
/// reads beside an answer. The end is kept when it is too long, because that
/// is where the most recent messages are.
fn prompt_context(payload: &Value) -> String {
    let joined = prose(Direction::Input, payload).join("\n");
    if joined.len() <= MAX_TEXT_BYTES {
        return joined;
    }
    let mut start = joined.len() - MAX_TEXT_BYTES;
    while !joined.is_char_boundary(start) {
        start += 1;
    }
    joined[start..].to_string()
}

fn report_hits(
    state: &ProxyState,
    policy: &CompiledGuardrail,
    direction: Direction,
    decision: &GuardDecision,
) {
    for hit in &decision.hits {
        let action = match hit.action {
            GuardrailAction::Block => "block",
            GuardrailAction::Redact => "redact",
        };
        state
            .metrics
            .guardrail_hits
            .get_or_create(&GuardrailLabels {
                policy: policy.name().to_string(),
                direction: direction.as_str(),
                action,
            })
            .inc();
        tracing::info!(
            policy = policy.name(),
            rule = %hit.rule,
            direction = direction.as_str(),
            action,
            "guardrail rule matched"
        );
    }
}

fn report_plugin(
    state: &ProxyState,
    policy: &str,
    plugin: &str,
    direction: Direction,
    outcome: &'static str,
) {
    state
        .metrics
        .guardrail_plugin_calls
        .get_or_create(&GuardrailPluginLabels {
            policy: policy.to_string(),
            plugin: plugin.to_string(),
            direction: direction.as_str(),
            outcome,
        })
        .inc();
}

fn upstream_read_error(err: UpstreamError) -> ApiError {
    match err {
        UpstreamError::TooLarge => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "upstream_error",
            "response_too_large",
            "upstream response exceeds the configured limit".into(),
        ),
        err => ApiError::bad_gateway(err.to_string()),
    }
}

async fn read_response(response: reqwest::Response, limit: usize) -> Result<Bytes, ApiError> {
    kalgateway_provider::read_response(response, limit)
        .await
        .map_err(upstream_read_error)
}

pub(crate) fn build(result: Result<Response, axum::http::Error>) -> Response {
    match result {
        Ok(response) => response,
        Err(err) => {
            tracing::error!(error = %err, "failed to build the relayed response");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

async fn add_shared_tokens(context: &RequestContext, tokens: Option<TokenUsage>) {
    if let (Some(store), Some(tokens)) = (&context.shared_tokens, tokens) {
        if let Err(error) = store
            .add_tokens(
                &context.caller_id,
                &context.client_model,
                (now_secs() / 60) as i64,
                tokens.total(),
            )
            .await
        {
            tracing::error!(%error,"could not record shared token charge");
        }
    }
}

/// A closure that records the request once its stream has ended.
fn finisher(
    state: &ProxyState,
    attempt: &Attempt,
    context: &RequestContext,
    status: u16,
) -> impl FnOnce(
    Option<TokenUsage>,
    bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
       + Send
       + 'static {
    let metrics = state.metrics.clone();
    let limiter = state.limiter.clone();
    let usage = state.usage.clone();
    let mut attempt = attempt.clone();
    let context = context.clone();
    let status = status.to_string();
    move |tokens, cancelled| {
        // Release capacity immediately, even if the usage writer is busy.
        attempt.lease.take();
        attempt.permit.take();
        Box::pin(async move {
            add_shared_tokens(&context, tokens).await;
            if !cancelled {
                if let Some(hold) = &attempt.reservation {
                    hold.settle(tokens).await;
                }
            }
            record_parts(
                &metrics,
                &limiter,
                usage.as_deref(),
                &attempt,
                &context,
                if cancelled { "499" } else { &status },
                tokens,
                None,
            )
            .await
        })
    }
}

async fn record(
    state: &ProxyState,
    attempt: &Attempt,
    context: &RequestContext,
    status: &str,
    tokens: Option<TokenUsage>,
    error: Option<String>,
) {
    record_parts(
        &state.metrics,
        &state.limiter,
        state.usage.as_deref(),
        attempt,
        context,
        status,
        tokens,
        error,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn record_parts(
    metrics: &Metrics,
    limiter: &Limiter,
    usage: Option<&UsageRecorder>,
    attempt: &Attempt,
    context: &RequestContext,
    status: &str,
    tokens: Option<TokenUsage>,
    error: Option<String>,
) {
    let latency_ms = context.started.elapsed().as_millis() as u64;
    let tokens = tokens.unwrap_or_default();
    let reported = tokens.input > 0 || tokens.output > 0;
    let cost_micros = attempt
        .pricing
        .filter(|_| reported)
        .map(|pricing| pricing.cost_micros(tokens.input, tokens.output));
    context.span.record("input_tokens", tokens.input);
    context.span.record("output_tokens", tokens.output);
    if let Some(cost) = cost_micros {
        context.span.record("cost_micros", cost);
    }

    if reported {
        metrics
            .tokens
            .get_or_create(&TokenLabels {
                model: context.client_model.clone(),
                kind: "input",
            })
            .inc_by(tokens.input);
        metrics
            .tokens
            .get_or_create(&TokenLabels {
                model: context.client_model.clone(),
                kind: "output",
            })
            .inc_by(tokens.output);
    }
    if context.local_tokens {
        limiter.record_tokens(
            &context.caller_id,
            &context.client_model,
            tokens.total(),
            now_secs(),
        );
    }

    let Some(recorder) = usage else {
        return;
    };
    recorder
        .record(UsageEvent {
            id: new_id(),
            at: now_rfc3339(),
            request_id: context.request_id.clone(),
            api_key_id: Some(context.caller_id.clone()),
            model_id: Some(context.client_model.clone()),
            provider: Some(attempt.provider.as_str().to_string()),
            upstream_model: Some(attempt.upstream_model.clone()),
            input_tokens: reported.then_some(tokens.input),
            output_tokens: reported.then_some(tokens.output),
            cached_tokens: tokens.cached,
            cost_micros,
            status: status.to_string(),
            latency_ms: Some(latency_ms),
            error,
        })
        .await;
}

async fn models(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let outcome = list_models(&state, &headers).await;
    let status = match &outcome {
        Ok(_) => StatusCode::OK.as_u16(),
        Err(err) => err.status.as_u16(),
    };
    count(&state, "models", status);
    outcome
}

async fn list_models(state: &ProxyState, headers: &HeaderMap) -> Result<Json<Value>, ApiError> {
    let runtime = state.runtime.load();
    let caller = authenticate(&runtime, headers)?;

    let mut names: Vec<&String> = runtime
        .models
        .keys()
        .chain(runtime.routes.keys())
        .filter(|name| caller.allows(name))
        .collect();
    names.sort();
    names.dedup();

    let data: Vec<Value> = names
        .into_iter()
        .map(|name| {
            let owned_by = runtime
                .models
                .get(name)
                .and_then(|model| runtime.provider_keys.get(&model.provider_key))
                .map(|key| key.provider.as_str())
                .unwrap_or("kalgateway");
            json!({ "id": name, "object": "model", "created": 0, "owned_by": owned_by })
        })
        .collect();

    Ok(Json(json!({ "object": "list", "data": data })))
}

#[cfg(test)]
mod tests {
    use super::{bearer_token, messages_token, ApiError, MessagesError};
    use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use kalgateway_limits::Rejection;

    fn headers_with(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(value).expect("header"),
        );
        headers
    }

    #[test]
    fn bearer_tokens_are_parsed_case_insensitively() {
        assert_eq!(bearer_token(&headers_with("Bearer abc")), Some("abc"));
        assert_eq!(bearer_token(&headers_with("bearer abc")), Some("abc"));
        assert_eq!(bearer_token(&headers_with("BEARER  abc ")), Some("abc"));
    }

    #[test]
    fn other_schemes_and_empty_tokens_are_rejected() {
        assert_eq!(bearer_token(&headers_with("Basic abc")), None);
        assert_eq!(bearer_token(&headers_with("Bearer ")), None);
        assert_eq!(bearer_token(&HeaderMap::new()), None);
    }

    #[test]
    fn anthropic_clients_may_send_the_key_in_x_api_key() {
        let mut headers = HeaderMap::new();
        assert_eq!(messages_token(&headers), None);

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer ki_2"),
        );
        assert_eq!(messages_token(&headers), Some("ki_2"));

        headers.insert("x-api-key", HeaderValue::from_static(" ki_1 "));
        assert_eq!(messages_token(&headers), Some("ki_1"));
    }

    #[tokio::test]
    async fn messages_errors_use_the_anthropic_shape() {
        let response = MessagesError(ApiError::unauthorized("invalid API key")).into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["type"], "error");
        assert_eq!(json["error"]["type"], "authentication_error");
        assert_eq!(json["error"]["message"], "invalid API key");
    }

    #[tokio::test]
    async fn errors_use_the_openai_shape() {
        let response = ApiError::not_found("the model x does not exist").into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["error"]["code"], "model_not_found");
        assert_eq!(json["error"]["type"], "invalid_request_error");
        assert!(json["error"]["param"].is_null());
    }

    #[tokio::test]
    async fn rate_limited_errors_say_when_to_try_again() {
        let response = ApiError::rate_limited(Rejection::Requests, 42).into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("42")
        );
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["error"]["type"], "rate_limit_error");
        assert_eq!(json["error"]["code"], "rate_limit_exceeded");
    }

    #[tokio::test]
    async fn rate_limited_messages_errors_use_the_anthropic_shape() {
        let response = MessagesError(ApiError::rate_limited(Rejection::Tokens, 7)).into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("7")
        );
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["type"], "error");
        assert_eq!(json["error"]["type"], "rate_limit_error");
    }
}
