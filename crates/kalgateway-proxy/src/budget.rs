//! Reserve estimated token spend before each paid attempt. A disconnected
//! caller or a provider that omits usage cannot turn the attempt into a free call.
use super::*;
use kalgateway_core::budget::{Budget, Windows};
use kalgateway_store::KalStore;

#[derive(Clone)]
pub(super) struct Reservation {
    store: Arc<dyn KalStore>,
    names: Vec<String>,
    day: i64,
    reserved: i64,
    pricing: Pricing,
    generation: bool,
}

impl Reservation {
    pub async fn refund(&self) {
        self.adjust(0).await;
    }

    pub async fn settle(&self, usage: Option<TokenUsage>) {
        let Some(tokens) = usage else { return };
        // A partial usage object or synthetic zero from a translator is
        // insufficient evidence to release a generation reservation.
        if (tokens.input == 0 && self.pricing.input_micros_per_1k != 0)
            || (self.generation && tokens.output == 0 && self.pricing.output_micros_per_1k != 0)
        {
            return;
        }
        let actual =
            i64::try_from(self.pricing.cost_nanos(tokens.input, tokens.output)).unwrap_or(i64::MAX);
        self.adjust(actual).await;
    }

    async fn adjust(&self, actual: i64) {
        if actual > self.reserved {
            tracing::warn!(
                actual,
                reserved = self.reserved,
                "reported spend exceeded estimate"
            );
        }
        if actual != self.reserved {
            if let Err(error) = self
                .store
                .adjust_budget(&self.names, self.day, actual - self.reserved)
                .await
            {
                tracing::error!(%error,"budget adjustment failed, reservation retained");
            }
        }
    }
}

fn unsupported() -> ApiError {
    ApiError::bad_request(
        "budget_unsupported",
        "budgeted requests require bounded text generation or embeddings",
    )
}

fn unbounded(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(unbounded),
        Value::Object(obj) => obj.iter().any(|(key, v)| {
            matches!(
                key.as_str(),
                "image_url"
                    | "image"
                    | "images"
                    | "inlineData"
                    | "inline_data"
                    | "fileData"
                    | "file_data"
                    | "file_id"
                    | "file_url"
                    | "file_data_base64"
                    | "audio"
                    | "input_audio"
                    | "video"
                    | "document"
                    | "previous_response_id"
                    | "conversation"
                    | "cachedContent"
                    | "cached_content"
                    | "tools"
                    | "toolConfig"
                    | "context"
                    | "prompt_id"
                    | "modalities"
                    | "responseModalities"
                    | "response_modalities"
                    | "additionalModelRequestFields"
            ) || (key == "type"
                && matches!(
                    v.as_str(),
                    Some("input_file" | "input_image" | "item_reference" | "image" | "document")
                ))
                || unbounded(v)
        }),
        _ => false,
    }
}

fn positive(value: &Value) -> Result<u64, ApiError> {
    value.as_u64().filter(|n| *n > 0).ok_or_else(unsupported)
}

fn completion_bound(endpoint: Endpoint, body: &Value) -> Result<u64, ApiError> {
    use Endpoint::*;
    if unbounded(body) || body["background"] == true {
        return Err(unsupported());
    }
    let (cap, count) = match endpoint {
        Images | Speech => return Err(unsupported()),
        Embeddings | OllamaEmbed => return Ok(0),
        Responses => {
            if body["prompt"].is_object() {
                return Err(unsupported());
            }
            (&body["max_output_tokens"], None)
        }
        Gemini | GeminiStream => {
            if body.get("generation_config").is_some()
                || body["generationConfig"].get("candidate_count").is_some()
            {
                return Err(unsupported());
            }
            (
                &body["generationConfig"]["maxOutputTokens"],
                body["generationConfig"].get("candidateCount"),
            )
        }
        OllamaChat | OllamaGenerate => (&body["options"]["num_predict"], None),
        Converse => (&body["inferenceConfig"]["maxTokens"], None),
        Completions | ChatCompletions => {
            if body.get("best_of").is_some()
                || (endpoint == Completions && !body["prompt"].is_string())
            {
                return Err(unsupported());
            }
            if body.get("max_completion_tokens").is_some() && body.get("max_tokens").is_some() {
                return Err(unsupported());
            }
            (
                body.get("max_completion_tokens")
                    .unwrap_or(&body["max_tokens"]),
                body.get("n"),
            )
        }
    };
    positive(cap)?
        .checked_mul(count.map(positive).transpose()?.unwrap_or(1))
        .ok_or_else(unsupported)
}

pub(super) async fn reserve(
    state: &ProxyState,
    budgets: &[Budget],
    endpoint: Endpoint,
    body: &mut Value,
    pricing: Option<Pricing>,
    stream: bool,
) -> Result<Option<Reservation>, ApiError> {
    let pricing =
        pricing.ok_or_else(|| ApiError::forbidden("a budgeted key requires model pricing"))?;
    if pricing.input_micros_per_1k == 0 && pricing.output_micros_per_1k == 0 {
        return Ok(None);
    }
    let output = completion_bound(endpoint, body)?;
    if stream && matches!(endpoint, Endpoint::ChatCompletions | Endpoint::Completions) {
        // Stream usage is optional in the OpenAI protocol.
        if let Some(options) = body.as_object_mut().and_then(|obj| {
            obj.entry("stream_options")
                .or_insert(json!({}))
                .as_object_mut()
        }) {
            options.insert("include_usage".into(), json!(true));
        }
    }
    // UTF-8 byte length plus framing is a conservative text estimate. The
    // provider's final token counts are authoritative when available.
    let input = (body.to_string().len() as u64).saturating_add(32);
    let amount = pricing.cost_nanos(input, output);
    if amount == 0 {
        return Ok(None);
    }
    let windows = Windows::now();
    let exhausted = || {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "insufficient_quota",
            "budget_exceeded",
            "insufficient remaining spending allowance for this request".into(),
        )
    };
    let reserved = i64::try_from(amount).map_err(|_| exhausted())?;
    match state.store.reserve_budget(budgets, windows, reserved).await {
        Ok(true) => Ok(Some(Reservation {
            store: state.store.clone(),
            names: budgets.iter().map(|b| b.name.clone()).collect(),
            day: windows.daily,
            reserved,
            generation: output > 0,
            pricing,
        })),
        Ok(false) => Err(exhausted()),
        Err(error) => {
            tracing::error!(%error,"budget check failed");
            Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "server_error",
                "budget_unavailable",
                "could not verify spending allowance".into(),
            ))
        }
    }
}
