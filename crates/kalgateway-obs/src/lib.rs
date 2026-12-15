//! Metrics and tracing for KalGateway.
//!
//! Metrics are exposed in OpenMetrics text format. Traces and logs are
//! exported over OpenTelemetry (OTLP) when an endpoint is configured, and
//! through no other exporter.

use std::sync::atomic::{AtomicI64, AtomicU64};

use prometheus_client::encoding::{text::encode, EncodeLabelSet};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

/// Label set for store poll outcomes.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct PollOutcome {
    pub outcome: &'static str,
}

/// Label set for build information.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct BuildInfo {
    pub version: &'static str,
}

/// Label set for proxied requests.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RequestLabels {
    pub endpoint: &'static str,
    pub status: String,
}

/// Label set for calls through the MCP and A2A gateways.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct GatewayLabels {
    /// mcp, a2a or a2a_card.
    pub surface: &'static str,
    /// The configured server or agent name.
    pub name: String,
    pub status: String,
}

/// Label set for tokens reported by upstreams.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct TokenLabels {
    pub model: String,
    pub kind: &'static str,
}

/// Label set for guardrail matches.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct GuardrailLabels {
    pub policy: String,
    pub direction: &'static str,
    pub action: &'static str,
}

/// Label set for guardrail plugin calls.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct GuardrailPluginLabels {
    pub policy: String,
    pub plugin: String,
    pub direction: &'static str,
    /// clean, rewritten, blocked or error.
    pub outcome: &'static str,
}

/// Every metric the gateway publishes.
pub struct Metrics {
    registry: Registry,
    pub snapshot_revision: Gauge<u64, AtomicU64>,
    pub snapshot_resources: Gauge<u64, AtomicU64>,
    pub snapshot_reloads: Counter<u64, AtomicU64>,
    pub snapshot_reload_errors: Counter<u64, AtomicU64>,
    pub store_healthy: Gauge<i64, AtomicI64>,
    pub store_polls: Family<PollOutcome, Counter<u64, AtomicU64>>,
    pub store_poll_duration_seconds: Histogram,
    pub requests: Family<RequestLabels, Counter<u64, AtomicU64>>,
    pub tokens: Family<TokenLabels, Counter<u64, AtomicU64>>,
    pub gateway_requests: Family<GatewayLabels, Counter<u64, AtomicU64>>,
    pub failovers: Counter<u64, AtomicU64>,
    pub overloaded: Counter<u64, AtomicU64>,
    pub rate_limited: Counter<u64, AtomicU64>,
    pub guardrail_hits: Family<GuardrailLabels, Counter<u64, AtomicU64>>,
    pub guardrail_plugin_calls: Family<GuardrailPluginLabels, Counter<u64, AtomicU64>>,
    pub cache_hits: Counter<u64, AtomicU64>,
    pub cache_misses: Counter<u64, AtomicU64>,
    pub build_info: Family<BuildInfo, Gauge<i64, AtomicI64>>,
}

impl Metrics {
    pub fn new(version: &'static str) -> Self {
        let mut registry = Registry::default();

        let snapshot_revision = Gauge::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_snapshot_revision",
            "Store revision of the loaded configuration snapshot",
            snapshot_revision.clone(),
        );

        let snapshot_resources = Gauge::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_snapshot_resources",
            "Number of resources in the loaded configuration snapshot",
            snapshot_resources.clone(),
        );

        let snapshot_reloads = Counter::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_snapshot_reloads",
            "Configuration snapshots loaded since start",
            snapshot_reloads.clone(),
        );

        let snapshot_reload_errors = Counter::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_snapshot_reload_errors",
            "Snapshot reloads that failed and kept the previous snapshot",
            snapshot_reload_errors.clone(),
        );

        let store_healthy = Gauge::<i64, AtomicI64>::default();
        registry.register(
            "kalgateway_store_healthy",
            "1 when the last store poll succeeded, 0 otherwise",
            store_healthy.clone(),
        );

        let store_polls = Family::<PollOutcome, Counter<u64, AtomicU64>>::default();
        registry.register(
            "kalgateway_store_polls",
            "Store revision polls by outcome",
            store_polls.clone(),
        );

        let store_poll_duration_seconds = Histogram::new([
            0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
        ]);
        registry.register(
            "kalgateway_store_poll_duration_seconds",
            "Duration of store revision polls",
            store_poll_duration_seconds.clone(),
        );

        let requests = Family::<RequestLabels, Counter<u64, AtomicU64>>::default();
        registry.register(
            "kalgateway_requests",
            "Proxied requests by endpoint and upstream status",
            requests.clone(),
        );

        let tokens = Family::<TokenLabels, Counter<u64, AtomicU64>>::default();
        registry.register(
            "kalgateway_tokens",
            "Tokens reported by upstreams, by client-facing model and kind",
            tokens.clone(),
        );

        let gateway_requests = Family::<GatewayLabels, Counter<u64, AtomicU64>>::default();
        registry.register(
            "kalgateway_gateway_requests",
            "Calls through the MCP and A2A gateways, by surface, name and status",
            gateway_requests.clone(),
        );

        let failovers = Counter::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_failovers",
            "Upstream attempts that moved on to another target",
            failovers.clone(),
        );

        let overloaded = Counter::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_overloaded",
            "Requests refused because all proxy slots were occupied",
            overloaded.clone(),
        );

        let rate_limited = Counter::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_rate_limited",
            "Requests refused by a limit policy",
            rate_limited.clone(),
        );

        let guardrail_hits = Family::<GuardrailLabels, Counter<u64, AtomicU64>>::default();
        registry.register(
            "kalgateway_guardrail_hits",
            "Guardrail rules that matched, by policy, direction and action",
            guardrail_hits.clone(),
        );

        let guardrail_plugin_calls =
            Family::<GuardrailPluginLabels, Counter<u64, AtomicU64>>::default();
        registry.register(
            "kalgateway_guardrail_plugin_calls",
            "Guardrail plugin calls by policy, plugin, direction and outcome",
            guardrail_plugin_calls.clone(),
        );

        let cache_hits = Counter::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_cache_hits",
            "Calls answered from the response cache",
            cache_hits.clone(),
        );

        let cache_misses = Counter::<u64, AtomicU64>::default();
        registry.register(
            "kalgateway_cache_misses",
            "Cacheable calls that had no stored answer",
            cache_misses.clone(),
        );

        let build_info = Family::<BuildInfo, Gauge<i64, AtomicI64>>::default();
        registry.register(
            "kalgateway_build_info",
            "Build information; the value is always 1",
            build_info.clone(),
        );
        build_info.get_or_create(&BuildInfo { version }).set(1);

        Self {
            registry,
            snapshot_revision,
            snapshot_resources,
            snapshot_reloads,
            snapshot_reload_errors,
            store_healthy,
            store_polls,
            store_poll_duration_seconds,
            requests,
            tokens,
            gateway_requests,
            failovers,
            overloaded,
            rate_limited,
            guardrail_hits,
            guardrail_plugin_calls,
            cache_hits,
            cache_misses,
            build_info,
        }
    }

    /// Render the registry in OpenMetrics text format.
    pub fn encode_text(&self) -> String {
        let mut out = String::new();
        encode(&mut out, &self.registry).expect("text encoding of metrics cannot fail");
        out
    }
}

mod telemetry;

pub use telemetry::{init_tracing, OtlpProtocol, OtlpSettings, Telemetry, TelemetryError};

#[cfg(test)]
mod tests {
    use super::{Metrics, PollOutcome, RequestLabels};

    #[test]
    fn encodes_registered_metrics() {
        let metrics = Metrics::new("0.1.0-test");
        metrics.snapshot_revision.set(4);
        metrics
            .store_polls
            .get_or_create(&PollOutcome { outcome: "ok" })
            .inc();
        metrics
            .requests
            .get_or_create(&RequestLabels {
                endpoint: "chat_completions",
                status: "200".to_string(),
            })
            .inc();

        let text = metrics.encode_text();
        assert!(text.contains("kalgateway_snapshot_revision 4"), "{text}");
        assert!(text.contains("kalgateway_store_polls_total"), "{text}");
        assert!(
            text.contains(
                "kalgateway_requests_total{endpoint=\"chat_completions\",status=\"200\"} 1"
            ),
            "{text}"
        );
        assert!(text.contains("version=\"0.1.0-test\""), "{text}");
    }
}
