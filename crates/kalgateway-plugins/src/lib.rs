//! Guardrail engines that run outside the gateway.
//!
//! LLM Guard, Llama Firewall, Microsoft Presidio and NVIDIA NeMo Guardrails
//! are separate services. A plugin is the small HTTP client that asks one of
//! them about a single piece of text and turns the answer into one of three
//! outcomes: nothing to report, a refusal, or different text to send on.
//!
//! Nothing here decides an engine's policy: which scanners run, which rails
//! are configured and which entities count are the engine's business. An
//! answer that cannot be understood is an error, never a pass.

use std::time::Duration;

use kalgateway_core::{Error, GuardrailPluginSpec, PluginAction, PluginOnError, Result};
use kalgateway_guard::Direction;
use serde_json::{json, Value};

/// The longest text one engine call may carry.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;

/// How much of an engine's own words a reason keeps.
const MAX_REASON_BYTES: usize = 200;

/// What an engine said about one string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing to report.
    Clean,
    /// The engine refused the text.
    Blocked { reason: String },
    /// The engine returned different text; the call goes on with it.
    Rewritten { text: String, reason: String },
}

/// Why an engine could not be asked, or could not be understood.
#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    #[error("the engine did not answer within {0} ms")]
    Timeout(u64),
    #[error("the engine could not be reached: {0}")]
    Unreachable(String),
    #[error("the engine answered {status}: {body}")]
    Status { status: u16, body: String },
    #[error("the engine's answer could not be read: {0}")]
    Malformed(String),
    #[error("text of {len} bytes is over the {max} byte limit")]
    TextTooLong { len: usize, max: usize },
    #[error("{0}")]
    Unconfigured(String),
}

/// One engine, ready to be asked about text.
#[derive(Debug)]
pub struct Plugin {
    name: String,
    engine: Engine,
    auth_token_env: Option<String>,
    on_error: PluginOnError,
    timeout_ms: u64,
    client: reqwest::Client,
}

#[derive(Debug)]
enum Engine {
    LlmGuard {
        base: String,
        scanners_suppress: Vec<String>,
    },
    LlamaFirewall {
        base: String,
    },
    Presidio {
        analyzer: String,
        anonymizer: Option<String>,
        action: PluginAction,
        language: String,
        entities: Vec<String>,
        score_threshold: Option<f64>,
    },
    NemoGuardrails {
        base: String,
        model: String,
        config_ids: Vec<String>,
    },
}

impl Plugin {
    /// Build a plugin from a stored spec. A spec the gateway cannot use is
    /// an error here, before it reaches the request path.
    pub fn compile(name: &str, spec: &GuardrailPluginSpec) -> Result<Self> {
        spec.validate()?;
        let timeout_ms = spec.timeout_ms();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(timeout_ms))
            .build()
            .map_err(|err| {
                Error::Internal(format!("plugin {name}: cannot build an http client: {err}"))
            })?;
        let base = spec.url().trim_end_matches('/').to_string();
        let engine = match spec {
            GuardrailPluginSpec::LlmGuard {
                scanners_suppress, ..
            } => Engine::LlmGuard {
                base,
                scanners_suppress: scanners_suppress.clone(),
            },
            GuardrailPluginSpec::LlamaFirewall { .. } => Engine::LlamaFirewall { base },
            GuardrailPluginSpec::Presidio {
                anonymizer_url,
                action,
                language,
                entities,
                score_threshold,
                ..
            } => Engine::Presidio {
                analyzer: base,
                anonymizer: anonymizer_url
                    .as_deref()
                    .map(|url| url.trim_end_matches('/').to_string()),
                action: *action,
                language: language.clone(),
                entities: entities.clone(),
                score_threshold: *score_threshold,
            },
            GuardrailPluginSpec::NemoGuardrails {
                model, config_ids, ..
            } => Engine::NemoGuardrails {
                base,
                model: model.clone(),
                config_ids: config_ids.clone(),
            },
        };
        Ok(Self {
            name: name.to_string(),
            engine,
            auth_token_env: spec.auth_token_env().map(str::to_string),
            on_error: spec.on_error(),
            timeout_ms,
            client,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The engine's wire name.
    pub fn engine(&self) -> &'static str {
        match self.engine {
            Engine::LlmGuard { .. } => "llm_guard",
            Engine::LlamaFirewall { .. } => "llama_firewall",
            Engine::Presidio { .. } => "presidio",
            Engine::NemoGuardrails { .. } => "nemo_guardrails",
        }
    }

    /// What the gateway does when this engine cannot answer.
    pub fn on_error(&self) -> PluginOnError {
        self.on_error
    }

    /// Ask the engine about one string.
    ///
    /// `prompt` is what the client sent, and is passed on when an output is
    /// checked: LLM Guard's output scanners read the prompt beside the answer.
    pub async fn inspect(
        &self,
        direction: Direction,
        text: &str,
        prompt: Option<&str>,
    ) -> std::result::Result<Outcome, PluginError> {
        if text.len() > MAX_TEXT_BYTES {
            return Err(PluginError::TextTooLong {
                len: text.len(),
                max: MAX_TEXT_BYTES,
            });
        }
        let token = self.token()?;
        let token = token.as_deref();
        match &self.engine {
            Engine::LlmGuard {
                base,
                scanners_suppress,
            } => {
                self.llm_guard(direction, text, prompt, base, scanners_suppress, token)
                    .await
            }
            Engine::LlamaFirewall { base } => {
                self.llama_firewall(direction, text, base, token).await
            }
            Engine::Presidio {
                analyzer,
                anonymizer,
                action,
                language,
                entities,
                score_threshold,
            } => {
                self.presidio(
                    text,
                    analyzer,
                    anonymizer,
                    *action,
                    language,
                    entities,
                    *score_threshold,
                    token,
                )
                .await
            }
            Engine::NemoGuardrails {
                base,
                model,
                config_ids,
            } => {
                self.nemo_guardrails(direction, text, base, model, config_ids, token)
                    .await
            }
        }
    }

    /// The bearer token, read at call time so a gateway that starts without it
    /// fails the call instead of guarding nothing.
    fn token(&self) -> std::result::Result<Option<String>, PluginError> {
        let Some(name) = self.auth_token_env.as_deref() else {
            return Ok(None);
        };
        match std::env::var(name) {
            Ok(value) if !value.trim().is_empty() => Ok(Some(value)),
            _ => Err(PluginError::Unconfigured(format!(
                "the environment variable {name} is not set"
            ))),
        }
    }

    async fn post(
        &self,
        url: &str,
        token: Option<&str>,
        body: &Value,
    ) -> std::result::Result<Value, PluginError> {
        let mut request = self.client.post(url).json(body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|err| {
            if err.is_timeout() {
                PluginError::Timeout(self.timeout_ms)
            } else {
                PluginError::Unreachable(clean(&err.to_string()))
            }
        })?;
        let status = response.status();
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| PluginError::Unreachable(clean(&err.to_string())))?
        {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                return Err(PluginError::Malformed(
                    "plugin response exceeds 1 MiB".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let text = String::from_utf8_lossy(&bytes);
        if !status.is_success() {
            return Err(PluginError::Status {
                status: status.as_u16(),
                body: clean(&text),
            });
        }
        serde_json::from_str(&text).map_err(|err| PluginError::Malformed(clean(&err.to_string())))
    }

    /// LLM Guard: /analyze/prompt for what a client sends, /analyze/output for
    /// what an upstream answered. A scanner that fails the text refuses the
    /// call; text a scanner sanitized is sent on in place of the original.
    async fn llm_guard(
        &self,
        direction: Direction,
        text: &str,
        prompt: Option<&str>,
        base: &str,
        scanners_suppress: &[String],
        token: Option<&str>,
    ) -> std::result::Result<Outcome, PluginError> {
        let (url, body, field) = match direction {
            Direction::Input => (
                format!("{base}/analyze/prompt"),
                json!({ "prompt": text, "scanners_suppress": scanners_suppress }),
                "sanitized_prompt",
            ),
            Direction::Output => (
                format!("{base}/analyze/output"),
                json!({
                    "prompt": prompt.unwrap_or_default(),
                    "output": text,
                    "scanners_suppress": scanners_suppress,
                }),
                "sanitized_output",
            ),
        };
        let answer = self.post(&url, token, &body).await?;
        let is_valid = answer
            .get("is_valid")
            .and_then(Value::as_bool)
            .ok_or_else(|| PluginError::Malformed("is_valid is missing".into()))?;
        let sanitized = answer
            .get(field)
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::Malformed(format!("{field} is missing")))?;
        let reason = scanner_scores(&answer);
        if !is_valid {
            return Ok(Outcome::Blocked { reason });
        }
        if sanitized == text {
            return Ok(Outcome::Clean);
        }
        Ok(Outcome::Rewritten {
            text: sanitized.to_string(),
            reason,
        })
    }

    /// Llama Firewall, through the sidecar in plugins/llama-firewall: one
    /// message in, one decision out. It cannot rewrite, so a decision that is
    /// not allow is a refusal.
    async fn llama_firewall(
        &self,
        direction: Direction,
        text: &str,
        base: &str,
        token: Option<&str>,
    ) -> std::result::Result<Outcome, PluginError> {
        let role = role_for(direction);
        let body = json!({ "role": role, "content": text });
        let answer = self.post(&format!("{base}/scan"), token, &body).await?;
        let decision = answer
            .get("decision")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::Malformed("decision is missing".into()))?;
        let status = answer
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("success");
        if status != "success" {
            return Err(PluginError::Malformed(format!(
                "the scan finished with status {}",
                clean(status)
            )));
        }
        let reason = llama_reason(&answer);
        match decision {
            "allow" => Ok(Outcome::Clean),
            "block" | "human_in_the_loop_required" => Ok(Outcome::Blocked { reason }),
            other => Err(PluginError::Malformed(format!(
                "unknown decision {}",
                clean(other)
            ))),
        }
    }

    /// Presidio: the analyzer names what it found, and with action redact the
    /// anonymizer rewrites the text around those findings.
    #[allow(clippy::too_many_arguments)]
    async fn presidio(
        &self,
        text: &str,
        analyzer: &str,
        anonymizer: &Option<String>,
        action: PluginAction,
        language: &str,
        entities: &[String],
        score_threshold: Option<f64>,
        token: Option<&str>,
    ) -> std::result::Result<Outcome, PluginError> {
        let mut body = json!({ "text": text, "language": language });
        if !entities.is_empty() {
            body["entities"] = json!(entities);
        }
        if let Some(score) = score_threshold {
            body["score_threshold"] = json!(score);
        }
        let answer = self
            .post(&format!("{analyzer}/analyze"), token, &body)
            .await?;
        let findings = answer
            .as_array()
            .ok_or_else(|| PluginError::Malformed("the analyzer did not return a list".into()))?;
        if findings.is_empty() {
            return Ok(Outcome::Clean);
        }
        let reason = entity_types(findings);
        if action == PluginAction::Block {
            return Ok(Outcome::Blocked { reason });
        }
        let Some(anonymizer) = anonymizer else {
            return Err(PluginError::Unconfigured(
                "presidio with action redact needs anonymizer_url".into(),
            ));
        };
        let body = json!({ "text": text, "analyzer_results": findings });
        let answer = self
            .post(&format!("{anonymizer}/anonymize"), token, &body)
            .await?;
        let rewritten = answer
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::Malformed("the anonymizer returned no text".into()))?;
        if rewritten == text {
            return Ok(Outcome::Clean);
        }
        Ok(Outcome::Rewritten {
            text: rewritten.to_string(),
            reason,
        })
    }

    /// NeMo Guardrails: /v1/checks runs the rails over one message without
    /// generating an answer. A blocking rail refuses the call; a rail that
    /// rewrote the message returns the text to send on.
    async fn nemo_guardrails(
        &self,
        direction: Direction,
        text: &str,
        base: &str,
        model: &str,
        config_ids: &[String],
        token: Option<&str>,
    ) -> std::result::Result<Outcome, PluginError> {
        let mut guardrails = json!({});
        if !config_ids.is_empty() {
            guardrails["config_ids"] = json!(config_ids);
        }
        let body = json!({
            "model": model,
            "messages": [{ "role": role_for(direction), "content": text }],
            "guardrails": guardrails,
        });
        let answer = self
            .post(&format!("{base}/v1/checks"), token, &body)
            .await?;
        let status = answer
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::Malformed("status is missing".into()))?;
        let content = answer
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::Malformed("content is missing".into()))?;
        let reason = nemo_reason(&answer);
        match status {
            "blocked" => Ok(Outcome::Blocked { reason }),
            "passed" | "modified" => {
                if content == text {
                    Ok(Outcome::Clean)
                } else {
                    Ok(Outcome::Rewritten {
                        text: content.to_string(),
                        reason,
                    })
                }
            }
            other => Err(PluginError::Malformed(format!(
                "unknown status {}",
                clean(other)
            ))),
        }
    }
}

/// The role an engine sees: what a client sent is a user message, what an
/// upstream answered is an assistant message.
fn role_for(direction: Direction) -> &'static str {
    match direction {
        Direction::Input => "user",
        Direction::Output => "assistant",
    }
}

/// One line of text from an engine: no control characters, and short.
fn clean(value: &str) -> String {
    let flattened: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = flattened.trim();
    if trimmed.chars().count() <= MAX_REASON_BYTES {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(MAX_REASON_BYTES).collect();
    format!("{kept}...")
}

/// LLM Guard reports a risk score per scanner; the names are the only clue
/// to which one objected.
fn scanner_scores(answer: &Value) -> String {
    let Some(scanners) = answer.get("scanners").and_then(Value::as_object) else {
        return "a scanner flagged the text".to_string();
    };
    if scanners.is_empty() {
        return "a scanner flagged the text".to_string();
    }
    let scores: Vec<String> = scanners
        .iter()
        .map(|(name, score)| {
            let score = score
                .as_f64()
                .map(|value| format!("{value:.2}"))
                .unwrap_or_else(|| "?".to_string());
            format!("{name}={score}")
        })
        .collect();
    clean(&scores.join(", "))
}

fn llama_reason(answer: &Value) -> String {
    let reason = answer.get("reason").and_then(Value::as_str).unwrap_or("");
    let score = answer
        .get("score")
        .and_then(Value::as_f64)
        .map(|value| format!(" (score {value:.2})"))
        .unwrap_or_default();
    if reason.trim().is_empty() {
        return clean(&format!("llama firewall blocked the text{score}"));
    }
    clean(&format!("{reason}{score}"))
}

fn entity_types(findings: &[Value]) -> String {
    let mut types: Vec<&str> = findings
        .iter()
        .filter_map(|finding| finding.get("entity_type").and_then(Value::as_str))
        .collect();
    types.sort_unstable();
    types.dedup();
    if types.is_empty() {
        return "presidio found personal data".to_string();
    }
    clean(&types.join(", "))
}

fn nemo_reason(answer: &Value) -> String {
    let rail = answer.get("rail").and_then(Value::as_str).unwrap_or("");
    let reason = answer.get("reason").and_then(Value::as_str).unwrap_or("");
    let joined = match (rail.trim().is_empty(), reason.trim().is_empty()) {
        (false, false) => format!("{rail}: {reason}"),
        (false, true) => rail.to_string(),
        (true, false) => reason.to_string(),
        (true, true) => "a rail stopped the text".to_string(),
    };
    clean(&joined)
}

#[cfg(test)]
mod tests {
    use super::{clean, entity_types, scanner_scores, MAX_REASON_BYTES};
    use serde_json::json;

    #[test]
    fn reasons_are_single_line_and_short() {
        assert_eq!(clean("  a\r\nb  "), "a  b");
        let long = "x".repeat(MAX_REASON_BYTES + 50);
        let capped = clean(&long);
        assert_eq!(capped.chars().count(), MAX_REASON_BYTES + 3);
        assert!(capped.ends_with("..."));
    }

    #[test]
    fn scanner_scores_name_the_scanners() {
        let answer = json!({ "scanners": { "PromptInjection": 0.9512, "Anonymize": 0.0 } });
        assert_eq!(
            scanner_scores(&answer),
            "Anonymize=0.00, PromptInjection=0.95"
        );
        assert_eq!(scanner_scores(&json!({})), "a scanner flagged the text");
    }

    #[test]
    fn entity_types_are_sorted_and_unique() {
        let findings = vec![
            json!({ "entity_type": "PERSON" }),
            json!({ "entity_type": "EMAIL_ADDRESS" }),
            json!({ "entity_type": "PERSON" }),
        ];
        assert_eq!(entity_types(&findings), "EMAIL_ADDRESS, PERSON");
        assert_eq!(entity_types(&[]), "presidio found personal data");
    }
}
