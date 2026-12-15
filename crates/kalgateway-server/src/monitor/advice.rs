//! Optional model explanation. A separate client never inherits proxy or admin credentials.
use anyhow::ensure;
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

use super::{trends::Signal, watch::Incident};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdviceConfig {
    pub endpoint: String,
    pub model: String,
    pub allowed_signals: Vec<Signal>,
    pub max_calls: u32,
    pub budget_micros: u64,
    pub reserve_per_call_micros: u64,
}

pub(super) struct Advisor {
    config: AdviceConfig,
    key: Option<String>,
    client: Client,
    marker: String,
}

impl Advisor {
    pub fn new(config: AdviceConfig, key: Option<String>, proxy_port: u16) -> anyhow::Result<Self> {
        let url = Url::parse(&config.endpoint)?;
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && local),
            "Watch requires HTTPS except on loopback"
        );
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.host().is_some(),
            "invalid Watch endpoint"
        );
        ensure!(
            !local || url.port_or_known_default() != Some(proxy_port),
            "Watch must use a separate model endpoint"
        );
        ensure!(
            !config.model.trim().is_empty()
                && !config.allowed_signals.is_empty()
                && config.max_calls > 0
                && config.reserve_per_call_micros > 0
                && config.budget_micros > 0,
            "Watch explanations require a model, approved signals and positive limits"
        );
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            config,
            key,
            client,
            marker: kalgateway_core::new_id(),
        })
    }

    pub fn sent(&self, headers: &axum::http::HeaderMap) -> bool {
        headers
            .get("x-kalgateway-watch")
            .is_some_and(|v| v == self.marker.as_str())
    }

    // Reserve the operator's worst-case cost even for timeouts and unparseable replies.
    pub fn reserve(&self, signal: Signal, calls: &mut u32) -> Result<(), &'static str> {
        if !self.config.allowed_signals.contains(&signal) {
            return Err("private");
        }
        if self.key.is_none() {
            return Err("missing_key");
        }
        if *calls >= self.config.max_calls
            || u64::from(*calls) >= self.config.budget_micros / self.config.reserve_per_call_micros
        {
            return Err("budget_exhausted");
        }
        *calls += 1;
        Ok(())
    }

    pub async fn explain(&self, incident: &Incident) -> Option<String> {
        let evidence = json!({"signal":incident.rule.signal,"current":incident.current,
            "previous":incident.previous,"observed":incident.observed,
            "threshold":incident.rule.threshold,"below":incident.rule.below,"change":incident.rule.change});
        let request = json!({"model":self.config.model,"max_tokens":180,"stream":false,"messages":[
            {"role":"system","content":"Explain this gateway threshold breach in two sentences. Suggest one check for an operator. Be explicit about uncertainty. Do not recommend policy changes."},
            {"role":"user","content":evidence.to_string()}
        ]});
        let mut response = self
            .client
            .post(&self.config.endpoint)
            .header("x-kalgateway-watch", &self.marker)
            .bearer_auth(self.key.as_ref()?)
            .json(&request)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 65536 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let parsed: Value = serde_json::from_slice(&bytes).ok()?;
        let reply = parsed
            .pointer("/choices/0/message/content")?
            .as_str()?
            .trim();
        if reply.is_empty() || reply.contains(self.key.as_deref()?) {
            return None;
        }
        Some(reply.chars().take(1200).collect())
    }
}
