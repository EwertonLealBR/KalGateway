//! Upstream adapters: one per wire format, built from a resolved provider key.
//!
//! Some adapters translate client requests. Native routes preserve provider payloads.

pub mod anthropic;
mod native;
pub use native::authorize;

use std::collections::BTreeMap;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::{self, Stream, StreamExt};
use kalgateway_core::Provider;

use reqwest::Client;
use serde_json::Value;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type BoxStream = Pin<Box<dyn Stream<Item = Result<Bytes, BoxError>> + Send>>;

/// What the proxy should send back to the client.
pub enum UpstreamBody {
    /// Relay the upstream response unchanged.
    Passthrough(reqwest::Response),
    /// A body the adapter produced, already in the client-facing shape.
    Translated {
        status: u16,
        content_type: &'static str,
        stream: BoxStream,
    },
}

impl UpstreamBody {
    /// The status the client will see.
    pub fn status(&self) -> u16 {
        match self {
            UpstreamBody::Passthrough(response) => response.status().as_u16(),
            UpstreamBody::Translated { status, .. } => *status,
        }
    }
}

/// The client-facing endpoint being proxied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    ChatCompletions,
    Completions,
    Embeddings,
    Responses,
    Speech,
    Images,
    Gemini,
    GeminiStream,
    Converse,
    OllamaChat,
    OllamaGenerate,
    OllamaEmbed,
}

impl Endpoint {
    /// Path appended to the provider base URL.
    pub const fn path(self) -> &'static str {
        match self {
            Endpoint::ChatCompletions => "chat/completions",
            Endpoint::Completions => "completions",
            Endpoint::Embeddings => "embeddings",
            Endpoint::Responses => "responses",
            Endpoint::Speech => "audio/speech",
            Endpoint::Images => "images/generations",
            Endpoint::Gemini => "generateContent",
            Endpoint::GeminiStream => "streamGenerateContent",
            Endpoint::Converse => "converse",
            Endpoint::OllamaChat => "api/chat",
            Endpoint::OllamaGenerate => "api/generate",
            Endpoint::OllamaEmbed => "api/embed",
        }
    }

    /// Stable label used in metrics and errors.
    pub const fn label(self) -> &'static str {
        match self {
            Endpoint::ChatCompletions => "chat_completions",
            Endpoint::Completions => "completions",
            Endpoint::Embeddings => "embeddings",
            Endpoint::Responses => "responses",
            Endpoint::Speech => "audio_speech",
            Endpoint::Images => "images_generations",
            Endpoint::Gemini => "generateContent",
            Endpoint::GeminiStream => "streamGenerateContent",
            Endpoint::Converse => "converse",
            Endpoint::OllamaChat => "api_chat",
            Endpoint::OllamaGenerate => "api_generate",
            Endpoint::OllamaEmbed => "api_embed",
        }
    }
}

/// Everything an adapter needs to reach one upstream.
#[derive(Debug, Clone)]
pub struct Target {
    pub max_response_bytes: usize,
    pub provider: Provider,
    pub base_url: String,
    pub secret: String,
    pub headers: BTreeMap<String, String>,
    pub upstream_model: String,
    /// The model name the client asked for; echoed in translated responses.
    pub client_model: String,
}

#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    #[error("upstream response exceeds the configured limit")]
    TooLarge,
    #[error("upstream request failed: {0}")]
    Transport(String),
    #[error("cannot translate the request: {0}")]
    Translate(String),
    #[error("provider {0} does not support the {1} endpoint yet")]
    Unsupported(Provider, &'static str),
}

#[async_trait]
pub trait Adapter: Send + Sync {
    /// Whether this adapter can serve the endpoint.
    fn supports(&self, endpoint: Endpoint) -> bool;

    /// Send the request upstream. The body already carries the upstream model
    /// name. The result is either the untouched upstream response or a body
    /// translated into the client-facing shape.
    async fn send(
        &self,
        client: &Client,
        target: &Target,
        endpoint: Endpoint,
        body: &Value,
        stream: bool,
    ) -> Result<UpstreamBody, UpstreamError>;

    /// Send for a client that speaks the Anthropic Messages shape. The body is
    /// already an Anthropic Messages request.
    async fn send_anthropic(
        &self,
        client: &Client,
        target: &Target,
        endpoint: Endpoint,
        body: &Value,
        stream: bool,
    ) -> Result<UpstreamBody, UpstreamError> {
        if endpoint != Endpoint::ChatCompletions {
            return Err(UpstreamError::Unsupported(
                target.provider,
                endpoint.label(),
            ));
        }
        let openai = anthropic::to_openai_request(body, &target.upstream_model)
            .map_err(|err| UpstreamError::Translate(err.to_string()))?;
        let upstream = self.send(client, target, endpoint, &openai, stream).await?;
        into_anthropic_body(
            upstream,
            target.client_model.clone(),
            target.max_response_bytes,
        )
        .await
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

fn once_stream(bytes: Bytes) -> BoxStream {
    Box::pin(stream::once(async move { Ok::<Bytes, BoxError>(bytes) }))
}

fn json_body(status: u16, value: &Value) -> UpstreamBody {
    UpstreamBody::Translated {
        status,
        content_type: "application/json",
        stream: once_stream(Bytes::from(value.to_string())),
    }
}

pub async fn read_response(
    response: reqwest::Response,
    limit: usize,
) -> Result<Bytes, UpstreamError> {
    let length = response.content_length().unwrap_or(0);
    if length > limit as u64 {
        return Err(UpstreamError::TooLarge);
    }
    // A length hint cannot force a large speculative allocation. Do not
    // allocate at all until a second chunk actually arrives.
    collect_limited(
        response.bytes_stream(),
        limit,
        (length as usize).min(512 * 1024),
    )
    .await
}

pub async fn collect_body(stream: BoxStream, limit: usize) -> Result<Bytes, UpstreamError> {
    collect_limited(stream, limit, 0).await
}

async fn collect_limited<S, E>(
    mut stream: S,
    limit: usize,
    hint: usize,
) -> Result<Bytes, UpstreamError>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    let mut first: Option<Bytes> = None;
    let mut buffer = Vec::new();
    let mut remaining = limit;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| UpstreamError::Transport(err.to_string()))?;
        if chunk.is_empty() {
            continue;
        }
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or(UpstreamError::TooLarge)?;
        if let Some(bytes) = first.take() {
            buffer.reserve_exact(hint.max(bytes.len() + chunk.len()));
            buffer.extend_from_slice(&bytes);
        }
        if buffer.is_empty() {
            first = Some(chunk);
        } else {
            buffer.extend_from_slice(&chunk);
        }
    }
    Ok(first.unwrap_or_else(|| Bytes::from(buffer)))
}

fn parse_json(raw: &[u8]) -> Result<Value, UpstreamError> {
    serde_json::from_slice(raw)
        .map_err(|err| UpstreamError::Translate(format!("upstream response is not JSON: {err}")))
}

/// Re-shape an OpenAI-shaped upstream body into the Anthropic Messages shape.
pub async fn into_anthropic_body(
    body: UpstreamBody,
    model: String,
    limit: usize,
) -> Result<UpstreamBody, UpstreamError> {
    match body {
        UpstreamBody::Passthrough(upstream) => {
            let status = upstream.status().as_u16();
            let is_stream = upstream
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("text/event-stream"));
            if status >= 400 {
                let raw = read_response(upstream, limit).await?;
                return Ok(json_body(status, &anthropic::to_anthropic_error(&raw)));
            }
            if is_stream {
                return Ok(UpstreamBody::Translated {
                    status,
                    content_type: "text/event-stream",
                    stream: anthropic::translate_openai_sse(upstream.bytes_stream(), model),
                });
            }
            let raw = read_response(upstream, limit).await?;
            let translated = anthropic::to_anthropic_response(&parse_json(&raw)?, &model)
                .map_err(|err| UpstreamError::Translate(err.to_string()))?;
            Ok(json_body(status, &translated))
        }
        UpstreamBody::Translated {
            status,
            content_type,
            stream,
        } => {
            if status >= 400 {
                let raw = collect_body(stream, limit).await?;
                return Ok(json_body(status, &anthropic::to_anthropic_error(&raw)));
            }
            if content_type == "text/event-stream" {
                return Ok(UpstreamBody::Translated {
                    status,
                    content_type,
                    stream: anthropic::translate_openai_sse(stream, model),
                });
            }
            let raw = collect_body(stream, limit).await?;
            let translated = anthropic::to_anthropic_response(&parse_json(&raw)?, &model)
                .map_err(|err| UpstreamError::Translate(err.to_string()))?;
            Ok(json_body(status, &translated))
        }
    }
}

/// Build the Messages API call: credentials, version header, provider extras.
fn anthropic_request(
    client: &Client,
    target: &Target,
    body: &Value,
    stream: bool,
) -> reqwest::RequestBuilder {
    let url = format!("{}/messages", target.base_url);
    let mut request = client.post(url).json(body);

    let has_own_credentials = target.headers.keys().any(|name| {
        name.eq_ignore_ascii_case("x-api-key") || name.eq_ignore_ascii_case("authorization")
    });
    if !has_own_credentials {
        request = request.header("x-api-key", &target.secret);
    }
    let has_version = target
        .headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("anthropic-version"));
    if !has_version {
        request = request.header("anthropic-version", anthropic::ANTHROPIC_VERSION);
    }
    for (name, value) in &target.headers {
        request = request.header(name, value);
    }
    if stream {
        request = request.header(reqwest::header::ACCEPT, "text/event-stream");
    }
    request
}

/// Adapter for OpenAI and every OpenAI-compatible endpoint.
pub struct OpenAiAdapter;

#[async_trait]
impl Adapter for OpenAiAdapter {
    fn supports(&self, endpoint: Endpoint) -> bool {
        matches!(
            endpoint,
            Endpoint::ChatCompletions
                | Endpoint::Completions
                | Endpoint::Embeddings
                | Endpoint::Responses
                | Endpoint::Speech
                | Endpoint::Images
        )
    }

    async fn send(
        &self,
        client: &Client,
        target: &Target,
        endpoint: Endpoint,
        body: &Value,
        stream: bool,
    ) -> Result<UpstreamBody, UpstreamError> {
        let bytes =
            serde_json::to_vec(body).map_err(|err| UpstreamError::Translate(err.to_string()))?;
        send_openai(client, target, endpoint, bytes.into(), stream).await
    }
}

/// Send an already encoded body using the same URL and authentication as the adapter.
pub async fn send_openai(
    client: &Client,
    target: &Target,
    endpoint: Endpoint,
    body: Bytes,
    stream: bool,
) -> Result<UpstreamBody, UpstreamError> {
    let url = format!("{}/{}", target.base_url, endpoint.path());
    let mut request = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body);
    request = authorize(request, target);
    if stream {
        request = request.header(reqwest::header::ACCEPT, "text/event-stream");
    }

    let upstream = request
        .send()
        .await
        .map_err(|err| UpstreamError::Transport(err.to_string()))?;
    Ok(UpstreamBody::Passthrough(upstream))
}

/// Adapter for the Anthropic Messages API. It serves chat completions only.
pub struct AnthropicAdapter;

#[async_trait]
impl Adapter for AnthropicAdapter {
    fn supports(&self, endpoint: Endpoint) -> bool {
        endpoint == Endpoint::ChatCompletions
    }

    async fn send(
        &self,
        client: &Client,
        target: &Target,
        endpoint: Endpoint,
        body: &Value,
        stream: bool,
    ) -> Result<UpstreamBody, UpstreamError> {
        if endpoint != Endpoint::ChatCompletions {
            return Err(UpstreamError::Unsupported(
                Provider::Anthropic,
                endpoint.label(),
            ));
        }

        let include_usage = body
            .pointer("/stream_options/include_usage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let request_body = anthropic::to_anthropic_request(body, &target.upstream_model, stream)
            .map_err(|err| UpstreamError::Translate(err.to_string()))?;

        let upstream = anthropic_request(client, target, &request_body, stream)
            .send()
            .await
            .map_err(|err| UpstreamError::Transport(err.to_string()))?;
        let status = upstream.status().as_u16();

        if !upstream.status().is_success() {
            let raw = read_response(upstream, target.max_response_bytes).await?;
            let error = anthropic::to_openai_error(&raw);
            return Ok(UpstreamBody::Translated {
                status,
                content_type: "application/json",
                stream: once_stream(Bytes::from(error.to_string())),
            });
        }

        if stream {
            return Ok(UpstreamBody::Translated {
                status,
                content_type: "text/event-stream",
                stream: anthropic::translate_sse(
                    upstream.bytes_stream(),
                    target.client_model.clone(),
                    include_usage,
                ),
            });
        }

        let raw = read_response(upstream, target.max_response_bytes).await?;
        let parsed: Value = serde_json::from_slice(&raw).map_err(|err| {
            UpstreamError::Translate(format!("upstream response is not JSON: {err}"))
        })?;
        let translated = anthropic::to_openai_response(&parsed, &target.client_model, now_secs())
            .map_err(|err| UpstreamError::Translate(err.to_string()))?;
        Ok(UpstreamBody::Translated {
            status,
            content_type: "application/json",
            stream: once_stream(Bytes::from(translated.to_string())),
        })
    }

    /// An Anthropic-speaking client talking to an Anthropic upstream needs no
    /// translation at all: only the model name is rewritten.
    async fn send_anthropic(
        &self,
        client: &Client,
        target: &Target,
        endpoint: Endpoint,
        body: &Value,
        stream: bool,
    ) -> Result<UpstreamBody, UpstreamError> {
        if endpoint != Endpoint::ChatCompletions {
            return Err(UpstreamError::Unsupported(
                Provider::Anthropic,
                endpoint.label(),
            ));
        }

        let mut request_body = body.clone();
        if let Some(object) = request_body.as_object_mut() {
            object.insert(
                "model".to_string(),
                Value::String(target.upstream_model.clone()),
            );
        }

        let upstream = anthropic_request(client, target, &request_body, stream)
            .send()
            .await
            .map_err(|err| UpstreamError::Transport(err.to_string()))?;
        Ok(UpstreamBody::Passthrough(upstream))
    }
}

/// Adapter for a provider wire format.
pub fn adapter_for(provider: Provider) -> Box<dyn Adapter> {
    match provider {
        Provider::OpenAi | Provider::OpenAiCompatible | Provider::AzureOpenAi => {
            Box::new(OpenAiAdapter)
        }
        Provider::Gemini | Provider::VertexAi | Provider::Ollama | Provider::Bedrock => {
            Box::new(native::Native(provider))
        }
        Provider::Anthropic => Box::new(AnthropicAdapter),
    }
}

#[cfg(test)]
mod tests {
    use super::{adapter_for, Endpoint};

    #[test]
    fn bounded_collection_reuses_a_single_chunk_and_checks_every_fragment() {
        use bytes::Bytes;
        use futures_util::{stream, FutureExt};
        let run = |chunks: Vec<Bytes>, limit, hint| {
            super::collect_limited(
                stream::iter(chunks.into_iter().map(Ok::<_, std::io::Error>)),
                limit,
                hint,
            )
            .now_or_never()
            .unwrap()
        };
        let first = Bytes::from_static(b"abc");
        let single = run(vec![Bytes::new(), first.clone()], 3, 3).unwrap();
        assert_eq!(single.as_ptr(), first.as_ptr());
        let pieces = vec![first.clone(), Bytes::new(), first.clone(), first];
        assert!(matches!(
            run(pieces.clone(), 8, 1),
            Err(super::UpstreamError::TooLarge)
        ));
        assert_eq!(run(pieces, 9, 9).unwrap(), b"abcabcabc"[..]);
        assert!(run(Vec::new(), 0, 0).unwrap().is_empty());
    }
    use kalgateway_core::Provider;

    #[test]
    fn endpoint_paths_and_labels_are_stable() {
        assert_eq!(Endpoint::ChatCompletions.path(), "chat/completions");
        assert_eq!(Endpoint::Completions.path(), "completions");
        assert_eq!(Endpoint::Embeddings.path(), "embeddings");
        assert_eq!(Endpoint::Embeddings.label(), "embeddings");
    }

    #[test]
    fn openai_shaped_providers_support_every_endpoint() {
        for provider in [Provider::OpenAi, Provider::OpenAiCompatible] {
            let adapter = adapter_for(provider);
            assert!(adapter.supports(Endpoint::ChatCompletions));
            assert!(adapter.supports(Endpoint::Completions));
            assert!(adapter.supports(Endpoint::Embeddings));
        }
    }

    #[test]
    fn anthropic_serves_chat_only() {
        let adapter = adapter_for(Provider::Anthropic);
        assert!(adapter.supports(Endpoint::ChatCompletions));
        assert!(!adapter.supports(Endpoint::Completions));
        assert!(!adapter.supports(Endpoint::Embeddings));
    }
}
