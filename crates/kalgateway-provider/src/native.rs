//! Native endpoints rewrite only the model and credentials.
use super::*;
use kalgateway_core::Provider::*;
use reqwest::{RequestBuilder, Url};

pub fn authorize(mut request: RequestBuilder, target: &Target) -> RequestBuilder {
    let header = match target.provider {
        AzureOpenAi => "api-key",
        Gemini => "x-goog-api-key",
        _ => "authorization",
    };
    if !target
        .headers
        .keys()
        .any(|key| key.eq_ignore_ascii_case(header))
    {
        request = match target.provider {
            Ollama if target.secret == "-" => request,
            AzureOpenAi | Gemini => request.header(header, &target.secret),
            _ => request.bearer_auth(&target.secret),
        };
    }
    for (key, value) in &target.headers {
        request = request.header(key, value);
    }
    request
}

pub struct Native(pub Provider);

#[async_trait]
impl Adapter for Native {
    fn supports(&self, endpoint: Endpoint) -> bool {
        matches!(
            (self.0, endpoint),
            (Gemini | VertexAi, Endpoint::Gemini | Endpoint::GeminiStream)
                | (Bedrock, Endpoint::Converse)
                | (
                    Ollama,
                    Endpoint::OllamaChat | Endpoint::OllamaGenerate | Endpoint::OllamaEmbed
                )
        )
    }

    async fn send(
        &self,
        client: &Client,
        target: &Target,
        endpoint: Endpoint,
        body: &Value,
        _stream: bool,
    ) -> Result<UpstreamBody, UpstreamError> {
        if !self.supports(endpoint) {
            return Err(UpstreamError::Unsupported(self.0, endpoint.label()));
        }
        let invalid = || UpstreamError::Translate("invalid provider base URL or model".into());
        let mut url = Url::parse(&target.base_url).map_err(|_| invalid())?;
        let model = &target.upstream_model;
        if matches!(model.as_str(), "." | "..") {
            return Err(invalid());
        }
        let mut segments = url.path_segments_mut().map_err(|_| invalid())?;
        segments.pop_if_empty();
        match self.0 {
            Gemini | VertexAi => {
                segments
                    .push("models")
                    .push(&format!("{model}:{}", endpoint.path()));
            }
            Bedrock => {
                segments.push("model").push(model).push("converse");
            }
            _ => {
                segments.extend(endpoint.path().split('/'));
            }
        }
        drop(segments);
        if endpoint == Endpoint::GeminiStream {
            url.query_pairs_mut().append_pair("alt", "sse");
        }
        let request = authorize(client.post(url), target);
        let request = if self.0 == Ollama {
            request.json(body)
        } else {
            let mut native = body.clone();
            if let Some(obj) = native.as_object_mut() {
                obj.remove("model");
            }
            request.json(&native)
        };
        request
            .send()
            .await
            .map(UpstreamBody::Passthrough)
            .map_err(|e| UpstreamError::Transport(e.without_url().to_string()))
    }
}
