use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::provider::Provider;

/// Non-secret configuration of an upstream credential. The secret itself is
/// stored encrypted and never appears here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderKeySpec {
    pub provider: Provider,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl ProviderKeySpec {
    /// Effective base URL, without a trailing slash.
    pub fn base_url(&self) -> Result<String> {
        let configured = self
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty());
        match configured {
            Some(url) => Ok(url.trim_end_matches('/').to_string()),
            None => {
                let default = self.provider.default_base_url();
                if default.is_empty() {
                    Err(Error::Invalid(
                        "base_url is required for this provider".into(),
                    ))
                } else {
                    Ok(default.to_string())
                }
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.base_url()?;
        if self
            .headers
            .keys()
            .any(|name| name.trim().is_empty() || name.contains(['\r', '\n']))
        {
            return Err(Error::Invalid("header names must be printable".into()));
        }
        if self
            .headers
            .values()
            .any(|value| value.contains(['\r', '\n']))
        {
            return Err(Error::Invalid("header values must be single-line".into()));
        }
        Ok(())
    }
}

/// A client-facing model name bound to an upstream model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSpec {
    /// Name of the provider_key resource holding the credential.
    pub provider_key: String,
    /// Model name sent upstream.
    pub upstream_model: String,
    /// What a call costs, when the operator has told us.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<Pricing>,
    /// Names of guardrail resources applied to calls through this model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guardrails: Vec<String>,
    /// Name of the cache policy that stores this model's answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_policy: Option<String>,
}

impl ModelSpec {
    pub fn validate(&self) -> Result<()> {
        crate::resource::validate_name(&self.provider_key)?;
        if self.upstream_model.trim().is_empty() {
            return Err(Error::Invalid("upstream_model must not be empty".into()));
        }
        for (index, name) in self.guardrails.iter().enumerate() {
            crate::resource::validate_name(name)?;
            if self.guardrails[..index].iter().any(|other| other == name) {
                return Err(Error::Invalid(format!("guardrail {name} is listed twice")));
            }
        }
        if let Some(policy) = &self.cache_policy {
            crate::resource::validate_name(policy)?;
        }
        Ok(())
    }
}

/// What a model costs, in USD micros per 1,000 tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    pub input_micros_per_1k: u64,
    pub output_micros_per_1k: u64,
}

impl Pricing {
    /// Cost of one call in USD micros, rounded down.
    pub const fn cost_micros(&self, input_tokens: u64, output_tokens: u64) -> u64 {
        self.cost_nanos(input_tokens, output_tokens) / 1000
    }

    pub const fn cost_nanos(&self, input: u64, output: u64) -> u64 {
        input
            .saturating_mul(self.input_micros_per_1k)
            .saturating_add(output.saturating_mul(self.output_micros_per_1k))
    }
}

/// How a routing model orders its targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingStrategy {
    /// Targets in declaration order; the later ones are failover.
    #[default]
    Priority,
    /// Smooth weighted round robin across the targets that are healthy.
    WeightedRoundRobin,
    Health,
    Latency,
    Cost,
    Capacity,
}

pub const MAX_ROUTE_TARGETS: usize = 16;
pub const MAX_ROUTE_RETRIES: u32 = 4;
pub const MAX_ROUTE_WEIGHT: u32 = 1000;
pub const MAX_ROUTE_COOLDOWN_MS: u64 = 600_000;

fn default_weight() -> u32 {
    1
}

fn default_retries() -> u32 {
    1
}

fn default_cooldown_ms() -> u64 {
    30_000
}

/// One model a routing model can send a request to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteTarget {
    /// Name of a model resource.
    pub model: String,
    /// Relative share of traffic under weighted round robin.
    #[serde(default = "default_weight")]
    pub weight: u32,
}

/// A client-facing name that fans out to several models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingModelSpec {
    pub targets: Vec<RouteTarget>,
    #[serde(default)]
    pub strategy: RoutingStrategy,
    /// Extra attempts after the first one fails. One retry means two attempts.
    #[serde(default = "default_retries")]
    pub retries: u32,
    /// How long a failing target is skipped before it is tried again.
    #[serde(default = "default_cooldown_ms")]
    pub cooldown_ms: u64,
}

impl RoutingModelSpec {
    pub fn validate(&self) -> Result<()> {
        if self.targets.is_empty() {
            return Err(Error::Invalid(
                "a routing model needs at least one target".into(),
            ));
        }
        if self.targets.len() > MAX_ROUTE_TARGETS {
            return Err(Error::Invalid(format!(
                "a routing model takes at most {MAX_ROUTE_TARGETS} targets"
            )));
        }
        for (index, target) in self.targets.iter().enumerate() {
            crate::resource::validate_name(&target.model)?;
            if target.weight == 0 || target.weight > MAX_ROUTE_WEIGHT {
                return Err(Error::Invalid(format!(
                    "weight must be between 1 and {MAX_ROUTE_WEIGHT}"
                )));
            }
            if self.targets[..index]
                .iter()
                .any(|other| other.model == target.model)
            {
                return Err(Error::Invalid(format!(
                    "target {} is listed twice",
                    target.model
                )));
            }
        }
        if self.retries > MAX_ROUTE_RETRIES {
            return Err(Error::Invalid(format!(
                "retries must be at most {MAX_ROUTE_RETRIES}"
            )));
        }
        if self.cooldown_ms > MAX_ROUTE_COOLDOWN_MS {
            return Err(Error::Invalid(format!(
                "cooldown_ms must be at most {MAX_ROUTE_COOLDOWN_MS}"
            )));
        }
        Ok(())
    }
}

/// What a caller key is allowed to consume in a minute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitPolicySpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_per_minute: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_minute: Option<u64>,
}

impl LimitPolicySpec {
    pub fn validate(&self) -> Result<()> {
        if self.requests_per_minute.is_none() && self.tokens_per_minute.is_none() {
            return Err(Error::Invalid(
                "a limit policy needs requests_per_minute, tokens_per_minute or both".into(),
            ));
        }
        if self.requests_per_minute == Some(0) || self.tokens_per_minute == Some(0) {
            return Err(Error::Invalid("limits must be greater than zero".into()));
        }
        Ok(())
    }
}

pub const MAX_CACHE_TTL_MS: u64 = 86_400_000;
pub const MAX_CACHE_ENTRIES: usize = 10_000;

fn default_cache_entries() -> usize {
    1_000
}

/// Who shares a cached answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheScope {
    /// Each caller key has its own cache.
    #[default]
    Caller,
    /// Every caller key shares one cache.
    Global,
}

/// How long a model's answers are kept, and for whom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CachePolicySpec {
    /// How long an answer stays usable.
    pub ttl_ms: u64,
    #[serde(default)]
    pub scope: CacheScope,
    /// Answers kept before the oldest is dropped.
    #[serde(default = "default_cache_entries")]
    pub max_entries: usize,
}

impl CachePolicySpec {
    pub fn validate(&self) -> Result<()> {
        if self.ttl_ms == 0 || self.ttl_ms > MAX_CACHE_TTL_MS {
            return Err(Error::Invalid(format!(
                "ttl_ms must be between 1 and {MAX_CACHE_TTL_MS}"
            )));
        }
        if self.max_entries == 0 || self.max_entries > MAX_CACHE_ENTRIES {
            return Err(Error::Invalid(format!(
                "max_entries must be between 1 and {MAX_CACHE_ENTRIES}"
            )));
        }
        Ok(())
    }
}

pub const MAX_GUARDRAIL_RULES: usize = 32;

/// What a guardrail does when a rule matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailMode {
    /// Refuse or rewrite what matches.
    #[default]
    Block,
    /// Report what matches and let it through unchanged.
    Monitor,
}

/// What a rule looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailMatcher {
    /// A case-insensitive substring.
    Keyword,
    /// A regular expression.
    Regex,
    /// An email address.
    Email,
    /// A phone number.
    Phone,
    /// A US social security number.
    Ssn,
    /// A payment card number.
    Card,
}

impl GuardrailMatcher {
    /// Whether the matcher is driven by a pattern the operator writes.
    pub const fn needs_pattern(self) -> bool {
        matches!(self, GuardrailMatcher::Keyword | GuardrailMatcher::Regex)
    }
}

/// What happens to what a rule matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailAction {
    /// Refuse the call, or report it in monitor mode.
    #[default]
    Block,
    /// Replace what matched with a placeholder.
    Redact,
}

/// One thing a guardrail looks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardrailRule {
    /// Reported in errors, logs and metrics.
    pub name: String,
    pub matcher: GuardrailMatcher,
    /// Required for keyword and regex matchers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(default)]
    pub action: GuardrailAction,
}

/// A guardrail: rules for what clients send and what upstreams answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardrailSpec {
    #[serde(default)]
    pub mode: GuardrailMode,
    /// Rules applied to what the client sends.
    #[serde(default)]
    pub input: Vec<GuardrailRule>,
    /// Rules applied to what the upstream answers.
    #[serde(default)]
    pub output: Vec<GuardrailRule>,
    /// Names of guardrail_plugin resources run on both sides of a call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<String>,
}

impl GuardrailSpec {
    pub fn validate(&self) -> Result<()> {
        if self.input.is_empty() && self.output.is_empty() && self.plugins.is_empty() {
            return Err(Error::Invalid(
                "a guardrail needs at least one rule or plugin".into(),
            ));
        }
        if self.plugins.len() > MAX_GUARDRAIL_PLUGINS {
            return Err(Error::Invalid(format!(
                "a guardrail takes at most {MAX_GUARDRAIL_PLUGINS} plugins"
            )));
        }
        for (index, name) in self.plugins.iter().enumerate() {
            crate::resource::validate_name(name)?;
            if self.plugins[..index].iter().any(|other| other == name) {
                return Err(Error::Invalid(format!("plugin {name} is listed twice")));
            }
        }
        for (label, rules) in [("input", &self.input), ("output", &self.output)] {
            if rules.len() > MAX_GUARDRAIL_RULES {
                return Err(Error::Invalid(format!(
                    "a guardrail takes at most {MAX_GUARDRAIL_RULES} {label} rules"
                )));
            }
            for (index, rule) in rules.iter().enumerate() {
                if rule.name.trim().is_empty() {
                    return Err(Error::Invalid(format!(
                        "{label} rule names must not be empty"
                    )));
                }
                if rules[..index].iter().any(|other| other.name == rule.name) {
                    return Err(Error::Invalid(format!(
                        "{label} rule {} is listed twice",
                        rule.name
                    )));
                }
                let pattern = rule.pattern.as_deref().map(str::trim);
                match (rule.matcher.needs_pattern(), pattern) {
                    (true, None | Some("")) => {
                        return Err(Error::Invalid(format!(
                            "rule {} needs a pattern",
                            rule.name
                        )));
                    }
                    (false, Some(_)) => {
                        return Err(Error::Invalid(format!(
                            "rule {} does not take a pattern",
                            rule.name
                        )));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

pub const MAX_GUARDRAIL_PLUGINS: usize = 8;
pub const MAX_PLUGIN_TIMEOUT_MS: u64 = 60_000;
pub const MIN_PLUGIN_TIMEOUT_MS: u64 = 50;
/// The longest list any engine option takes.
pub const MAX_PLUGIN_LIST: usize = 32;

fn default_plugin_timeout_ms() -> u64 {
    3_000
}

fn default_presidio_language() -> String {
    "en".to_string()
}

/// What a plugin does with text an engine flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginAction {
    /// Refuse the call.
    #[default]
    Block,
    /// Send the engine's anonymized text instead and let the call through.
    Redact,
}

/// What happens when an engine cannot be reached, does not answer in time, or
/// answers something the gateway cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginOnError {
    /// Refuse the call: an engine that is down must not quietly stop guarding.
    #[default]
    Block,
    /// Let the call through and record the failure.
    Allow,
}

/// An out-of-process guardrail engine and how to reach it.
///
/// Every engine runs as its own service. KalGateway ships no engine code and
/// speaks HTTP to them, one text string at a time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "engine", rename_all = "snake_case", deny_unknown_fields)]
pub enum GuardrailPluginSpec {
    /// The LLM Guard API service: `POST /analyze/prompt` and `POST /analyze/output`.
    LlmGuard {
        /// Base URL of the service.
        url: String,
        /// Environment variable holding the bearer token, when the service asks for one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_token_env: Option<String>,
        #[serde(default = "default_plugin_timeout_ms")]
        timeout_ms: u64,
        #[serde(default)]
        on_error: PluginOnError,
        /// Scanner class names to leave out of this call.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scanners_suppress: Vec<String>,
    },
    /// The Llama Firewall sidecar: `POST /scan`.
    LlamaFirewall {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_token_env: Option<String>,
        #[serde(default = "default_plugin_timeout_ms")]
        timeout_ms: u64,
        #[serde(default)]
        on_error: PluginOnError,
    },
    /// Microsoft Presidio: `POST /analyze` on the analyzer, and
    /// `POST /anonymize` on the anonymizer when the action is redact.
    Presidio {
        /// Base URL of the analyzer.
        url: String,
        /// Base URL of the anonymizer. Required when the action is redact.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anonymizer_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_token_env: Option<String>,
        #[serde(default = "default_plugin_timeout_ms")]
        timeout_ms: u64,
        #[serde(default)]
        on_error: PluginOnError,
        #[serde(default)]
        action: PluginAction,
        #[serde(default = "default_presidio_language")]
        language: String,
        /// Entity types to look for; empty looks for every supported entity.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        entities: Vec<String>,
        /// Lowest score an entity needs to count.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        score_threshold: Option<f64>,
    },
    /// The NeMo Guardrails API server: `POST /v1/checks`.
    NemoGuardrails {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_token_env: Option<String>,
        #[serde(default = "default_plugin_timeout_ms")]
        timeout_ms: u64,
        #[serde(default)]
        on_error: PluginOnError,
        /// The model the rails call. The server replaces its configuration's
        /// main model with this name, so it must be one the configuration can
        /// reach. The endpoint requires the field.
        model: String,
        /// Configuration ids to combine; empty uses the server's default.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        config_ids: Vec<String>,
    },
}

impl GuardrailPluginSpec {
    /// The engine's wire name.
    pub const fn engine(&self) -> &'static str {
        match self {
            GuardrailPluginSpec::LlmGuard { .. } => "llm_guard",
            GuardrailPluginSpec::LlamaFirewall { .. } => "llama_firewall",
            GuardrailPluginSpec::Presidio { .. } => "presidio",
            GuardrailPluginSpec::NemoGuardrails { .. } => "nemo_guardrails",
        }
    }

    /// The base URL the engine is reached at.
    pub fn url(&self) -> &str {
        match self {
            GuardrailPluginSpec::LlmGuard { url, .. }
            | GuardrailPluginSpec::LlamaFirewall { url, .. }
            | GuardrailPluginSpec::Presidio { url, .. }
            | GuardrailPluginSpec::NemoGuardrails { url, .. } => url,
        }
    }

    /// How long one engine call may take.
    pub const fn timeout_ms(&self) -> u64 {
        match self {
            GuardrailPluginSpec::LlmGuard { timeout_ms, .. }
            | GuardrailPluginSpec::LlamaFirewall { timeout_ms, .. }
            | GuardrailPluginSpec::Presidio { timeout_ms, .. }
            | GuardrailPluginSpec::NemoGuardrails { timeout_ms, .. } => *timeout_ms,
        }
    }

    /// What to do when the engine cannot answer.
    pub const fn on_error(&self) -> PluginOnError {
        match self {
            GuardrailPluginSpec::LlmGuard { on_error, .. }
            | GuardrailPluginSpec::LlamaFirewall { on_error, .. }
            | GuardrailPluginSpec::Presidio { on_error, .. }
            | GuardrailPluginSpec::NemoGuardrails { on_error, .. } => *on_error,
        }
    }

    /// The environment variable holding the bearer token, when there is one.
    pub fn auth_token_env(&self) -> Option<&str> {
        match self {
            GuardrailPluginSpec::LlmGuard { auth_token_env, .. }
            | GuardrailPluginSpec::LlamaFirewall { auth_token_env, .. }
            | GuardrailPluginSpec::Presidio { auth_token_env, .. }
            | GuardrailPluginSpec::NemoGuardrails { auth_token_env, .. } => {
                auth_token_env.as_deref()
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        service_url(self.url())?;
        if let Some(name) = self.auth_token_env() {
            env_var_name(name)?;
        }
        let timeout = self.timeout_ms();
        if !(MIN_PLUGIN_TIMEOUT_MS..=MAX_PLUGIN_TIMEOUT_MS).contains(&timeout) {
            return Err(Error::Invalid(format!(
                "timeout_ms must be between {MIN_PLUGIN_TIMEOUT_MS} and {MAX_PLUGIN_TIMEOUT_MS}"
            )));
        }
        match self {
            GuardrailPluginSpec::LlmGuard {
                scanners_suppress, ..
            } => plugin_list("scanners_suppress", scanners_suppress),
            GuardrailPluginSpec::LlamaFirewall { .. } => Ok(()),
            GuardrailPluginSpec::Presidio {
                anonymizer_url,
                action,
                language,
                entities,
                score_threshold,
                ..
            } => {
                if language.trim().is_empty() {
                    return Err(Error::Invalid("language must not be empty".into()));
                }
                if let Some(url) = anonymizer_url {
                    service_url(url)?;
                }
                if *action == PluginAction::Redact && anonymizer_url.is_none() {
                    return Err(Error::Invalid(
                        "presidio with action redact needs anonymizer_url".into(),
                    ));
                }
                if let Some(score) = score_threshold {
                    if !score.is_finite() || !(0.0..=1.0).contains(score) {
                        return Err(Error::Invalid(
                            "score_threshold must be between 0 and 1".into(),
                        ));
                    }
                }
                plugin_list("entities", entities)
            }
            GuardrailPluginSpec::NemoGuardrails {
                model, config_ids, ..
            } => {
                if model.trim().is_empty() {
                    return Err(Error::Invalid("model must not be empty".into()));
                }
                plugin_list("config_ids", config_ids)
            }
        }
    }
}

/// An engine URL: absolute http or https, with no whitespace.
fn service_url(url: &str) -> Result<()> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    let host = rest.filter(|rest| !rest.is_empty() && !rest.starts_with('/'));
    let clean = !url.is_empty()
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && url.trim() == url;
    match (host, clean) {
        (Some(_), true) => Ok(()),
        _ => Err(Error::Invalid(
            "url must be an absolute http or https url without whitespace".into(),
        )),
    }
}

/// The name of an environment variable, not its value.
fn env_var_name(name: &str) -> Result<()> {
    let mut chars = name.chars();
    let first = chars.next().unwrap_or(' ');
    let valid = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name.len() <= 128;
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid(
            "auth_token_env must be an environment variable name".into(),
        ))
    }
}

fn plugin_list(label: &str, items: &[String]) -> Result<()> {
    if items.len() > MAX_PLUGIN_LIST {
        return Err(Error::Invalid(format!(
            "{label} takes at most {MAX_PLUGIN_LIST} entries"
        )));
    }
    if items.iter().any(|item| item.trim().is_empty()) {
        return Err(Error::Invalid(format!("{label} entries must not be empty")));
    }
    Ok(())
}
pub const MIN_GATEWAY_TIMEOUT_MS: u64 = 100;
pub const MAX_GATEWAY_TIMEOUT_MS: u64 = 600_000;
/// The longest list a gateway spec takes.
pub const MAX_GATEWAY_LIST: usize = 256;
pub const MAX_GATEWAY_HEADERS: usize = 32;
pub const MAX_GATEWAY_NAME_BYTES: usize = 128;

fn default_gateway_timeout_ms() -> u64 {
    30_000
}

/// Headers a spec may not set: credentials, framing, and the MCP headers that
/// must mirror the request body.
fn reserved_header(name: &str) -> bool {
    const RESERVED: [&str; 8] = [
        "authorization",
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "upgrade",
        "origin",
        "cookie",
    ];
    let lower = name.to_ascii_lowercase();
    RESERVED.contains(&lower.as_str()) || lower.starts_with("mcp-")
}

/// Static headers sent to an upstream on every call.
fn gateway_headers(headers: &BTreeMap<String, String>) -> Result<()> {
    if headers.len() > MAX_GATEWAY_HEADERS {
        return Err(Error::Invalid(format!(
            "headers takes at most {MAX_GATEWAY_HEADERS} entries"
        )));
    }
    for (name, value) in headers {
        if name.trim().is_empty() || name.contains(['\r', '\n', ':']) {
            return Err(Error::Invalid("header names must be printable".into()));
        }
        if reserved_header(name) {
            return Err(Error::Invalid(format!(
                "header {name} is set by the gateway and cannot be configured"
            )));
        }
        if value.contains(['\r', '\n']) {
            return Err(Error::Invalid("header values must be single-line".into()));
        }
    }
    Ok(())
}

/// How long an upstream has to start answering. A stream that has begun is
/// relayed for as long as it lasts.
fn gateway_timeout(timeout_ms: u64) -> Result<()> {
    if (MIN_GATEWAY_TIMEOUT_MS..=MAX_GATEWAY_TIMEOUT_MS).contains(&timeout_ms) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "timeout_ms must be between {MIN_GATEWAY_TIMEOUT_MS} and {MAX_GATEWAY_TIMEOUT_MS}"
        )))
    }
}

/// A name a client may reach a tool by.
fn gateway_tool_names(tools: &[String]) -> Result<()> {
    if tools.len() > 1 && tools.iter().any(|name| name == "*") {
        return Err(Error::Invalid(
            "wildcard access must be the only allowed tool".into(),
        ));
    }
    if tools.len() > MAX_GATEWAY_LIST {
        return Err(Error::Invalid(format!(
            "allowed_tools takes at most {MAX_GATEWAY_LIST} entries"
        )));
    }
    for (index, tool) in tools.iter().enumerate() {
        if tool.trim().is_empty() || tool.len() > MAX_GATEWAY_NAME_BYTES {
            return Err(Error::Invalid(format!(
                "tool names must be between 1 and {MAX_GATEWAY_NAME_BYTES} bytes"
            )));
        }
        if tools[..index].iter().any(|other| other == tool) {
            return Err(Error::Invalid(format!("tool {tool} is listed twice")));
        }
    }
    Ok(())
}

/// A browser origin, as it appears in an Origin header: scheme and authority only.
fn gateway_origins(origins: &[String]) -> Result<()> {
    if origins.len() > MAX_GATEWAY_LIST {
        return Err(Error::Invalid(format!(
            "allowed_origins takes at most {MAX_GATEWAY_LIST} entries"
        )));
    }
    for (index, origin) in origins.iter().enumerate() {
        let authority = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .filter(|rest| {
                !rest.is_empty()
                    && !rest.contains(['/', '?', '#'])
                    && !rest.chars().any(|c| c.is_whitespace() || c.is_control())
            });
        if authority.is_none() {
            return Err(Error::Invalid(format!(
                "origin {origin} must be a scheme and authority, such as https://app.example"
            )));
        }
        if origins[..index].iter().any(|other| other == origin) {
            return Err(Error::Invalid(format!("origin {origin} is listed twice")));
        }
    }
    Ok(())
}

/// An MCP server the gateway relays to, and what a caller may do with it.
///
/// The gateway keeps the protocol revision the client speaks: it forwards the
/// request and the answer as they are, and adds the caller key, the per-key
/// access list, the request limit and the tool allowlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerSpec {
    /// The server's MCP endpoint: the URL every request is POSTed to.
    pub url: String,
    /// Environment variable holding the bearer token the gateway sends
    /// upstream. The token itself is never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token_env: Option<String>,
    /// Extra headers sent upstream on every call.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// How long the server has to start answering.
    #[serde(default = "default_gateway_timeout_ms")]
    pub timeout_ms: u64,
    /// Tools a caller may list and call. Empty denies all. A sole wildcard grants all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    /// Browser origins allowed to reach this server. Empty refuses every
    /// request that carries an Origin header, so a page in a browser cannot
    /// reach the server through the gateway unless it is named here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_origins: Vec<String>,
}

impl McpServerSpec {
    pub fn validate(&self) -> Result<()> {
        service_url(&self.url)?;
        if let Some(name) = &self.auth_token_env {
            env_var_name(name)?;
        }
        gateway_headers(&self.headers)?;
        gateway_timeout(self.timeout_ms)?;
        gateway_tool_names(&self.allowed_tools)?;
        gateway_origins(&self.allowed_origins)
    }
}

/// An A2A agent the gateway relays to.
///
/// The gateway serves the agent's card with its own endpoint in place of the
/// agent's, and relays the JSON-RPC binding to the agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct A2aAgentSpec {
    /// The agent's JSON-RPC endpoint.
    pub url: String,
    /// Where the agent's card is published. Defaults to the well-known path
    /// on the endpoint's own origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_url: Option<String>,
    /// Environment variable holding the bearer token the gateway sends
    /// upstream. The token itself is never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token_env: Option<String>,
    /// Extra headers sent upstream on every call.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// How long the agent has to start answering.
    #[serde(default = "default_gateway_timeout_ms")]
    pub timeout_ms: u64,
}

impl A2aAgentSpec {
    /// Where the agent's card is read from.
    pub fn card_url(&self) -> Result<String> {
        match self
            .card_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            Some(url) => Ok(url.to_string()),
            None => {
                let (scheme, rest) = self.url.split_once("://").ok_or_else(|| {
                    Error::Invalid("url must be an absolute http or https url".into())
                })?;
                let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
                if authority.is_empty() {
                    return Err(Error::Invalid("url must name a host".into()));
                }
                Ok(format!(
                    "{scheme}://{authority}/.well-known/agent-card.json"
                ))
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        service_url(&self.url)?;
        if let Some(url) = &self.card_url {
            service_url(url)?;
        }
        self.card_url()?;
        if let Some(name) = &self.auth_token_env {
            env_var_name(name)?;
        }
        gateway_headers(&self.headers)?;
        gateway_timeout(self.timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CachePolicySpec, CacheScope, GuardrailAction, GuardrailMatcher, GuardrailMode,
        GuardrailRule, GuardrailSpec, LimitPolicySpec, ModelSpec, Pricing, ProviderKeySpec,
        RouteTarget, RoutingModelSpec, RoutingStrategy,
    };
    use crate::provider::Provider;

    #[test]
    fn base_url_defaults_per_provider() {
        let openai = ProviderKeySpec {
            provider: Provider::OpenAi,
            base_url: None,
            headers: Default::default(),
        };
        assert_eq!(
            openai.base_url().expect("default"),
            "https://api.openai.com/v1"
        );

        let custom = ProviderKeySpec {
            provider: Provider::OpenAiCompatible,
            base_url: None,
            headers: Default::default(),
        };
        assert!(custom.base_url().is_err());
    }

    #[test]
    fn base_url_drops_trailing_slashes() {
        let spec = ProviderKeySpec {
            provider: Provider::OpenAiCompatible,
            base_url: Some("https://llm.internal/v1/".into()),
            headers: Default::default(),
        };
        assert_eq!(spec.base_url().expect("url"), "https://llm.internal/v1");
    }

    #[test]
    fn header_injection_is_rejected() {
        let spec = ProviderKeySpec {
            provider: Provider::OpenAi,
            base_url: None,
            headers: [("X-Trace".to_string(), "a\r\nX-Evil: 1".to_string())]
                .into_iter()
                .collect(),
        };
        assert!(spec.validate().is_err());
    }

    #[test]
    fn model_spec_requires_a_provider_key_and_upstream_model() {
        let ok = ModelSpec {
            provider_key: "openai-main".into(),
            upstream_model: "gpt-4o-mini".into(),
            pricing: None,
            guardrails: Vec::new(),
            cache_policy: None,
        };
        assert!(ok.validate().is_ok());

        let missing = ModelSpec {
            provider_key: "openai-main".into(),
            upstream_model: "  ".into(),
            pricing: None,
            guardrails: Vec::new(),
            cache_policy: None,
        };
        assert!(missing.validate().is_err());
    }

    #[test]
    fn model_specs_without_pricing_stay_unchanged_on_the_wire() {
        let spec = ModelSpec {
            provider_key: "openai-main".into(),
            upstream_model: "gpt-4o-mini".into(),
            pricing: None,
            guardrails: Vec::new(),
            cache_policy: None,
        };
        let json = serde_json::to_value(&spec).expect("serialize");
        assert!(json.get("pricing").is_none(), "{json}");
        assert!(json.get("guardrails").is_none(), "{json}");
        assert!(json.get("cache_policy").is_none(), "{json}");
    }

    #[test]
    fn pricing_costs_are_whole_micros() {
        let pricing = Pricing {
            input_micros_per_1k: 150,
            output_micros_per_1k: 600,
        };
        assert_eq!(pricing.cost_micros(1000, 500), 450);
        assert_eq!(pricing.cost_micros(1, 1), 0, "sub-micro costs round down");
        assert_eq!(pricing.cost_micros(0, 0), 0);
    }

    #[test]
    fn a_model_may_name_guardrails_once_each() {
        let spec = ModelSpec {
            provider_key: "openai-main".into(),
            upstream_model: "gpt-4o-mini".into(),
            pricing: None,
            guardrails: vec!["pii".into(), "pii".into()],
            cache_policy: None,
        };
        assert!(spec.validate().is_err());
    }

    #[test]
    fn a_cache_policy_needs_a_usable_ttl_and_size() {
        let policy: CachePolicySpec =
            serde_json::from_value(serde_json::json!({ "ttl_ms": 60_000 })).expect("parse");
        assert_eq!(policy.scope, CacheScope::Caller);
        assert_eq!(policy.max_entries, 1_000);
        assert!(policy.validate().is_ok());

        for bad in [
            serde_json::json!({ "ttl_ms": 0 }),
            serde_json::json!({ "ttl_ms": 86_400_001 }),
            serde_json::json!({ "ttl_ms": 1_000, "max_entries": 0 }),
            serde_json::json!({ "ttl_ms": 1_000, "max_entries": 10_001 }),
        ] {
            let policy: CachePolicySpec = serde_json::from_value(bad.clone()).expect("parse");
            assert!(policy.validate().is_err(), "{bad}");
        }
    }

    fn rule(name: &str, matcher: GuardrailMatcher, pattern: Option<&str>) -> GuardrailRule {
        GuardrailRule {
            name: name.into(),
            matcher,
            pattern: pattern.map(str::to_string),
            action: GuardrailAction::Block,
        }
    }

    #[test]
    fn guardrails_need_rules_with_unique_names() {
        let empty = GuardrailSpec::default();
        assert!(empty.validate().is_err());

        let duplicate = GuardrailSpec {
            mode: GuardrailMode::Block,
            input: vec![
                rule("pii", GuardrailMatcher::Email, None),
                rule("pii", GuardrailMatcher::Phone, None),
            ],
            output: Vec::new(),
            plugins: Vec::new(),
        };
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn only_keyword_and_regex_rules_take_a_pattern() {
        let missing = GuardrailSpec {
            mode: GuardrailMode::Block,
            input: vec![rule("secret", GuardrailMatcher::Keyword, None)],
            output: Vec::new(),
            plugins: Vec::new(),
        };
        assert!(missing.validate().is_err());

        let unexpected = GuardrailSpec {
            mode: GuardrailMode::Block,
            input: vec![rule("pii", GuardrailMatcher::Email, Some(".*"))],
            output: Vec::new(),
            plugins: Vec::new(),
        };
        assert!(unexpected.validate().is_err());

        let fine = GuardrailSpec {
            mode: GuardrailMode::Monitor,
            input: vec![rule("secret", GuardrailMatcher::Keyword, Some("hunter2"))],
            output: vec![rule("pii", GuardrailMatcher::Email, None)],
            plugins: Vec::new(),
        };
        assert!(fine.validate().is_ok());
    }

    use super::{GuardrailPluginSpec, PluginAction, PluginOnError};

    #[test]
    fn plugin_specs_parse_per_engine_with_defaults() {
        let llm_guard: GuardrailPluginSpec = serde_json::from_value(serde_json::json!({
            "engine": "llm_guard",
            "url": "http://127.0.0.1:8000",
        }))
        .expect("parse");
        assert_eq!(llm_guard.engine(), "llm_guard");
        assert_eq!(llm_guard.timeout_ms(), 3_000);
        assert_eq!(llm_guard.on_error(), PluginOnError::Block);
        assert!(llm_guard.validate().is_ok());

        let presidio: GuardrailPluginSpec = serde_json::from_value(serde_json::json!({
            "engine": "presidio",
            "url": "http://127.0.0.1:5002",
            "anonymizer_url": "http://127.0.0.1:5001",
            "action": "redact",
            "entities": ["PERSON"],
            "score_threshold": 0.5,
        }))
        .expect("parse");
        assert_eq!(presidio.engine(), "presidio");
        assert!(presidio.validate().is_ok());

        let nemo: GuardrailPluginSpec = serde_json::from_value(serde_json::json!({
            "engine": "nemo_guardrails",
            "url": "http://127.0.0.1:8000",
            "model": "meta/llama-3.1-8b-instruct",
            "config_ids": ["content_safety"],
        }))
        .expect("parse");
        assert!(nemo.validate().is_ok());

        let firewall: GuardrailPluginSpec = serde_json::from_value(serde_json::json!({
            "engine": "llama_firewall",
            "url": "http://127.0.0.1:8080/",
            "timeout_ms": 500,
            "on_error": "allow",
            "auth_token_env": "LLAMA_FIREWALL_TOKEN",
        }))
        .expect("parse");
        assert_eq!(firewall.on_error(), PluginOnError::Allow);
        assert_eq!(firewall.auth_token_env(), Some("LLAMA_FIREWALL_TOKEN"));
        assert!(firewall.validate().is_ok());
    }

    #[test]
    fn plugin_specs_refuse_what_they_cannot_use() {
        for bad in [
            serde_json::json!({ "engine": "llm_guard" }),
            serde_json::json!({ "engine": "llm_guard", "url": "ftp://host" }),
            serde_json::json!({ "engine": "llm_guard", "url": "http://host", "timeout_ms": 10 }),
            serde_json::json!({ "engine": "llm_guard", "url": "http://host", "auth_token_env": "1BAD" }),
            serde_json::json!({ "engine": "llm_guard", "url": "http://host", "action": "redact" }),
            serde_json::json!({ "engine": "nemo_guardrails", "url": "http://host" }),
            serde_json::json!({ "engine": "presidio", "url": "http://host", "action": "redact" }),
            serde_json::json!({ "engine": "presidio", "url": "http://host", "score_threshold": 2.0 }),
            serde_json::json!({ "engine": "llama_firewall", "url": "http://host", "entities": ["X"] }),
            serde_json::json!({ "engine": "not_an_engine", "url": "http://host" }),
        ] {
            let refused = match serde_json::from_value::<GuardrailPluginSpec>(bad.clone()) {
                Ok(spec) => spec.validate().is_err(),
                Err(_) => true,
            };
            assert!(refused, "{bad}");
        }
    }

    #[test]
    fn a_guardrail_may_be_plugins_alone() {
        let spec = GuardrailSpec {
            mode: GuardrailMode::Block,
            input: Vec::new(),
            output: Vec::new(),
            plugins: vec!["llm-guard".into()],
        };
        assert!(spec.validate().is_ok());

        let twice = GuardrailSpec {
            plugins: vec!["llm-guard".into(), "llm-guard".into()],
            ..GuardrailSpec::default()
        };
        assert!(twice.validate().is_err());

        let many = GuardrailSpec {
            plugins: (0..9).map(|index| format!("p{index}")).collect(),
            ..GuardrailSpec::default()
        };
        assert!(many.validate().is_err());
    }

    #[test]
    fn plugin_actions_and_error_policies_have_wire_names() {
        assert_eq!(
            serde_json::to_value(PluginAction::Redact).expect("json"),
            "redact"
        );
        assert_eq!(
            serde_json::to_value(PluginOnError::Allow).expect("json"),
            "allow"
        );
    }
    #[test]
    fn routing_specs_default_to_priority_with_one_retry() {
        let spec: RoutingModelSpec = serde_json::from_value(serde_json::json!({
            "targets": [{ "model": "alpha" }],
        }))
        .expect("parse");
        assert_eq!(spec.strategy, RoutingStrategy::Priority);
        assert_eq!(spec.retries, 1);
        assert_eq!(spec.cooldown_ms, 30_000);
        assert_eq!(spec.targets[0].weight, 1);
        assert!(spec.validate().is_ok());
    }

    #[test]
    fn routing_specs_reject_broken_target_lists() {
        let empty = RoutingModelSpec {
            targets: Vec::new(),
            strategy: RoutingStrategy::Priority,
            retries: 1,
            cooldown_ms: 1000,
        };
        assert!(empty.validate().is_err());

        let duplicate = RoutingModelSpec {
            targets: vec![
                RouteTarget {
                    model: "alpha".into(),
                    weight: 1,
                },
                RouteTarget {
                    model: "alpha".into(),
                    weight: 2,
                },
            ],
            ..empty.clone()
        };
        assert!(duplicate.validate().is_err());

        let zero_weight = RoutingModelSpec {
            targets: vec![RouteTarget {
                model: "alpha".into(),
                weight: 0,
            }],
            ..empty.clone()
        };
        assert!(zero_weight.validate().is_err());

        let too_many_retries = RoutingModelSpec {
            targets: vec![RouteTarget {
                model: "alpha".into(),
                weight: 1,
            }],
            retries: 5,
            ..empty
        };
        assert!(too_many_retries.validate().is_err());
    }

    #[test]
    fn limit_policies_need_at_least_one_positive_limit() {
        assert!(LimitPolicySpec::default().validate().is_err());
        assert!(LimitPolicySpec {
            requests_per_minute: Some(0),
            tokens_per_minute: None,
        }
        .validate()
        .is_err());
        assert!(LimitPolicySpec {
            requests_per_minute: Some(60),
            tokens_per_minute: None,
        }
        .validate()
        .is_ok());
    }

    use super::{A2aAgentSpec, McpServerSpec};

    fn mcp_server() -> McpServerSpec {
        serde_json::from_value(serde_json::json!({
            "url": "https://mcp.example/mcp",
        }))
        .expect("parse")
    }

    #[test]
    fn an_mcp_server_defaults_to_every_tool_and_no_browser_origin() {
        let spec = mcp_server();
        assert_eq!(spec.timeout_ms, 30_000);
        assert!(spec.allowed_tools.is_empty());
        assert!(spec.allowed_origins.is_empty());
        assert!(spec.auth_token_env.is_none());
        assert!(spec.validate().is_ok());
    }

    #[test]
    fn an_mcp_server_takes_an_allowlist_of_tools_and_origins() {
        let spec: McpServerSpec = serde_json::from_value(serde_json::json!({
            "url": "https://mcp.example/mcp",
            "auth_token_env": "MCP_TOKEN",
            "headers": { "X-Tenant": "acme" },
            "timeout_ms": 1_500,
            "allowed_tools": ["search", "fetch"],
            "allowed_origins": ["https://app.example", "http://localhost:5173"],
        }))
        .expect("parse");
        assert!(spec.validate().is_ok());
        assert_eq!(spec.allowed_tools.len(), 2);
    }

    #[test]
    fn an_mcp_server_refuses_what_it_cannot_use() {
        let base = mcp_server();
        let with = |change: serde_json::Value| -> bool {
            let mut spec = serde_json::to_value(&base).expect("json");
            let object = spec.as_object_mut().expect("object");
            for (key, value) in change.as_object().expect("object") {
                object.insert(key.clone(), value.clone());
            }
            match serde_json::from_value::<McpServerSpec>(spec) {
                Ok(spec) => spec.validate().is_err(),
                Err(_) => true,
            }
        };

        for bad in [
            serde_json::json!({ "url": "ftp://mcp.example" }),
            serde_json::json!({ "url": "https://mcp.example/with space" }),
            serde_json::json!({ "timeout_ms": 10 }),
            serde_json::json!({ "timeout_ms": 600_001 }),
            serde_json::json!({ "auth_token_env": "1BAD" }),
            serde_json::json!({ "headers": { "Authorization": "Bearer x" } }),
            serde_json::json!({ "headers": { "Mcp-Name": "search" } }),
            serde_json::json!({ "headers": { "X-Bad": "a\r\nX-Evil: 1" } }),
            serde_json::json!({ "allowed_tools": ["search", "search"] }),
            serde_json::json!({ "allowed_tools": ["  "] }),
            serde_json::json!({ "allowed_origins": ["https://app.example/path"] }),
            serde_json::json!({ "allowed_origins": ["*"] }),
            serde_json::json!({ "allowed_origins": ["https://a.example", "https://a.example"] }),
        ] {
            assert!(with(bad.clone()), "{bad}");
        }
    }

    #[test]
    fn an_a2a_agent_finds_its_card_on_the_endpoint_origin() {
        let spec: A2aAgentSpec = serde_json::from_value(serde_json::json!({
            "url": "https://agent.example/a2a/rpc?tenant=acme",
        }))
        .expect("parse");
        assert_eq!(
            spec.card_url().expect("card url"),
            "https://agent.example/.well-known/agent-card.json"
        );
        assert!(spec.validate().is_ok());

        let explicit: A2aAgentSpec = serde_json::from_value(serde_json::json!({
            "url": "https://agent.example/rpc",
            "card_url": "https://agent.example/cards/main.json",
        }))
        .expect("parse");
        assert_eq!(
            explicit.card_url().expect("card url"),
            "https://agent.example/cards/main.json"
        );
        assert!(explicit.validate().is_ok());
    }

    #[test]
    fn an_a2a_agent_refuses_what_it_cannot_use() {
        for bad in [
            serde_json::json!({ "url": "agent.example/rpc" }),
            serde_json::json!({ "url": "https://agent.example/rpc", "card_url": "ftp://x" }),
            serde_json::json!({ "url": "https://agent.example/rpc", "timeout_ms": 0 }),
            serde_json::json!({ "url": "https://agent.example/rpc", "auth_token_env": "has-dash" }),
            serde_json::json!({ "url": "https://agent.example/rpc", "headers": { "Host": "x" } }),
            serde_json::json!({ "url": "https://agent.example/rpc", "allowed_tools": ["x"] }),
        ] {
            let refused = match serde_json::from_value::<A2aAgentSpec>(bad.clone()) {
                Ok(spec) => spec.validate().is_err(),
                Err(_) => true,
            };
            assert!(refused, "{bad}");
        }
    }
}
