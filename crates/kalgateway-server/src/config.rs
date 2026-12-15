use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::num::{NonZeroU16, NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::time::Duration;

use kalgateway_core::{Error, Result};
use kalgateway_obs::{OtlpProtocol, OtlpSettings};
use kalgateway_store::StoreTarget;
use serde::Deserialize;

/// Bootstrap configuration. Only what is needed to reach the store lives here;
/// every resource lives in the database.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_log_level")]
    pub log_level: String,
    pub store: StoreConfig,
    #[serde(default)]
    pub proxy: ProxyConfig,
    #[serde(default)]
    pub control: ControlConfig,
    #[serde(default)]
    pub metrics: MetricsConfig,
    #[serde(default)]
    pub snapshot: SnapshotConfig,
    #[serde(default)]
    pub usage: UsageConfig,
    #[serde(default)]
    pub telemetry: TelemetryConfig,
    #[serde(default)]
    pub scope: crate::monitor::ScopeConfig,
    #[serde(default)]
    pub watch: crate::monitor::WatchConfig,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| Error::Config(format!("cannot read {}: {err}", path.display())))?;
        let config: Self = serde_yaml_ng::from_str(&text)
            .map_err(|err| Error::Config(format!("invalid {}: {err}", path.display())))?;
        config.proxy.validate()?;
        if config.usage.journal_dir.is_some() && config.usage.queue_wait_ms.is_some() {
            return Err(Error::Config(
                "queue_wait_ms applies only to memory-backed usage".into(),
            ));
        }
        Ok(config)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreConfig {
    /// A file path or a file: URL for a local database, or a remote URL.
    pub url: String,
    #[serde(default)]
    pub auth_token: Option<String>,
}

impl StoreConfig {
    pub fn target(&self) -> Result<StoreTarget> {
        let url = self.url.trim();
        if url.is_empty() {
            return Err(Error::Config("store.url must not be empty".into()));
        }
        if let Some(path) = url.strip_prefix("file:") {
            return Ok(StoreTarget::Local {
                path: path.to_string(),
            });
        }
        if url.starts_with("libsql://") || url.starts_with("https://") || url.starts_with("http://")
        {
            let auth_token = self.auth_token.clone().ok_or_else(|| {
                Error::Config("store.auth_token is required for a remote store".into())
            })?;
            return Ok(StoreTarget::Remote {
                url: url.to_string(),
                auth_token,
            });
        }
        Ok(StoreTarget::Local {
            path: url.to_string(),
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(default)]
pub struct ProxyConfig {
    pub profile: Profile,
    pub worker_threads: Option<NonZeroU16>,
    pub pool_max_idle_per_host: Option<usize>,
    pub pool_idle_timeout_ms: Option<NonZeroU64>,
    pub http2: bool,
    pub prewarm_provider_keys: Vec<String>,
    pub listen_backlog: Option<NonZeroU16>,
    pub provider_pools: BTreeMap<String, ProviderPool>,
    pub access_log_every: u64,
    pub upstreams: BTreeMap<String, kalgateway_proxy::upstream::Policy>,
    pub addr: SocketAddr,
    pub max_body_bytes: NonZeroUsize,
    pub max_response_bytes: NonZeroUsize,
    pub persistent_limits: bool,
    pub max_in_flight: Option<NonZeroU16>,
    pub read_timeout_ms: Option<NonZeroU64>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Edge,
    #[default]
    Balanced,
    HighThroughput,
}

/// Dedicated pool for a named credential. No background polling or synthetic inference.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPool {
    pub max_connecting: NonZeroU16,
    pub max_idle: Option<NonZeroU16>,
    pub prewarm: Option<NonZeroU16>,
}

impl ProxyConfig {
    pub fn validate(&self) -> Result<()> {
        for (name, pool) in &self.provider_pools {
            let warm = pool.prewarm.map_or(0, |n| n.get());
            let idle = pool
                .max_idle
                .map_or_else(|| self.idle_limit(), |n| usize::from(n.get()));
            if name.trim().is_empty()
                || warm > 32
                || usize::from(warm) > idle
                || warm > pool.max_connecting.get()
                || (warm > 0 && !self.prewarm_provider_keys.contains(name))
            {
                return Err(Error::Config("provider_pools needs a key name. Prewarming requires an allowlisted key and at most 32, max_connecting and max_idle probes".into()));
            }
        }
        for (name, policy) in &self.upstreams {
            if !policy.valid() || name.trim().is_empty() {
                return Err(Error::Config("proxy.upstreams requires a key name, 0 < min <= initial <= max, a positive target_ms and paired max_queue/queue_ms".into()));
            }
        }
        if self.worker_threads.is_some_and(|v| v.get() > 256) {
            return Err(Error::Config(
                "worker_threads must be between 1 and 256".into(),
            ));
        }
        Ok(())
    }
    pub fn workers(&self, cpus: usize) -> Option<usize> {
        self.worker_threads
            .map(|n| usize::from(n.get()))
            .or(match self.profile {
                Profile::Edge => Some(cpus.clamp(1, 2)),
                Profile::Balanced => None,
                Profile::HighThroughput => Some(cpus.clamp(1, 32)),
            })
    }
    pub fn idle_limit(&self) -> usize {
        self.pool_max_idle_per_host.unwrap_or(match self.profile {
            Profile::Edge => 8,
            Profile::Balanced => 1024,
            Profile::HighThroughput => 2048,
        })
    }
    pub fn idle_timeout(&self) -> Duration {
        self.pool_idle_timeout_ms
            .map(|ms| Duration::from_millis(ms.get()))
            .unwrap_or_else(|| {
                Duration::from_secs(if self.profile == Profile::Edge {
                    30
                } else {
                    90
                })
            })
    }
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            profile: Profile::default(),
            worker_threads: None,
            pool_max_idle_per_host: None,
            pool_idle_timeout_ms: None,
            http2: true,
            prewarm_provider_keys: Vec::new(),
            listen_backlog: None,
            provider_pools: BTreeMap::new(),
            access_log_every: 100,
            upstreams: BTreeMap::new(),
            addr: default_proxy_addr(),
            max_body_bytes: NonZeroUsize::new(kalgateway_proxy::MAX_BODY_BYTES).unwrap(),
            max_response_bytes: NonZeroUsize::new(16 * 1024 * 1024).unwrap(),
            persistent_limits: false,
            max_in_flight: None,
            read_timeout_ms: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlConfig {
    #[serde(default)]
    pub identities: BTreeMap<String, kalgateway_admin::IdentityConfig>,
    #[serde(default = "default_control_addr")]
    pub addr: SocketAddr,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            addr: default_control_addr(),
            identities: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsConfig {
    #[serde(default = "default_metrics_addr")]
    pub addr: SocketAddr,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            addr: default_metrics_addr(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotConfig {
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u64,
}

impl Default for SnapshotConfig {
    fn default() -> Self {
        Self {
            poll_interval_ms: default_poll_interval_ms(),
        }
    }
}

impl SnapshotConfig {
    /// Poll interval, floored so a misconfiguration cannot spin the store.
    pub fn interval(&self) -> Duration {
        Duration::from_millis(self.poll_interval_ms.max(100))
    }
}

/// How usage events are batched on their way to the store.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageConfig {
    pub queue_wait_ms: Option<NonZeroU16>,
    #[serde(default)]
    pub journal_dir: Option<std::path::PathBuf>,
    #[serde(default)]
    pub retention_days: Option<std::num::NonZeroU32>,
    #[serde(default)]
    pub summary_days: Option<std::num::NonZeroU32>,
    /// Events per write.
    #[serde(default = "default_usage_batch_size")]
    pub batch_size: usize,
    /// Longest an event waits before a partial batch is written.
    #[serde(default = "default_usage_flush_interval_ms")]
    pub flush_interval_ms: u64,
}

impl Default for UsageConfig {
    fn default() -> Self {
        Self {
            journal_dir: None,
            queue_wait_ms: None,
            retention_days: None,
            summary_days: None,
            batch_size: default_usage_batch_size(),
            flush_interval_ms: default_usage_flush_interval_ms(),
        }
    }
}

impl UsageConfig {
    pub fn flush_interval(&self) -> Duration {
        Duration::from_millis(self.flush_interval_ms.max(50))
    }
}

/// Where traces and logs are exported.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryConfig {
    /// An OpenTelemetry collector; without it the gateway only writes to stdout.
    #[serde(default)]
    pub otlp: Option<OtlpConfig>,
}

/// An OpenTelemetry collector to export to.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtlpConfig {
    /// Collector base URL, for example http://127.0.0.1:4317.
    pub endpoint: String,
    #[serde(default)]
    pub protocol: OtlpProtocolConfig,
    /// Reported as the OpenTelemetry service.name resource attribute.
    #[serde(default = "default_service_name")]
    pub service_name: String,
    /// Extra headers, for a collector behind an authenticating proxy.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OtlpProtocolConfig {
    /// gRPC over HTTP/2, usually port 4317.
    #[default]
    Grpc,
    /// Protobuf over HTTP, usually port 4318.
    HttpProtobuf,
}

impl OtlpConfig {
    /// Check the operator's settings and hand them to the exporter.
    pub fn settings(&self) -> Result<OtlpSettings> {
        let endpoint = self.endpoint.trim();
        if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
            return Err(Error::Config(
                "telemetry.otlp.endpoint must start with http:// or https://".into(),
            ));
        }
        let service_name = self.service_name.trim();
        if service_name.is_empty() {
            return Err(Error::Config(
                "telemetry.otlp.service_name must not be empty".into(),
            ));
        }
        Ok(OtlpSettings {
            endpoint: endpoint.to_string(),
            protocol: match self.protocol {
                OtlpProtocolConfig::Grpc => OtlpProtocol::Grpc,
                OtlpProtocolConfig::HttpProtobuf => OtlpProtocol::HttpProtobuf,
            },
            service_name: service_name.to_string(),
            headers: self.headers.clone(),
        })
    }
}

fn default_service_name() -> String {
    "kalgateway".to_string()
}

fn default_usage_batch_size() -> usize {
    500
}

fn default_usage_flush_interval_ms() -> u64 {
    1_000
}

fn default_log_level() -> String {
    "info".to_string()
}

fn default_proxy_addr() -> SocketAddr {
    "0.0.0.0:8000".parse().expect("valid default proxy address")
}

fn default_control_addr() -> SocketAddr {
    "127.0.0.1:8001"
        .parse()
        .expect("valid default control address")
}

fn default_metrics_addr() -> SocketAddr {
    "127.0.0.1:9100"
        .parse()
        .expect("valid default metrics address")
}

fn default_poll_interval_ms() -> u64 {
    2_000
}

#[cfg(test)]
mod tests {
    use super::Config;
    use kalgateway_obs::OtlpProtocol;

    #[test]
    fn journal_and_memory_queue_wait_cannot_be_combined() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            "store: {url: 'file:db'}\nusage: {journal_dir: /tmp/example, queue_wait_ms: 5}",
        )
        .unwrap();
        assert!(Config::load(file.path())
            .unwrap_err()
            .to_string()
            .contains("queue_wait_ms"));
    }

    #[test]
    fn parses_a_minimal_config() {
        let config: Config =
            serde_yaml_ng::from_str("store:\n  url: file:./kalgateway.db\n").expect("valid config");
        assert_eq!(config.log_level, "info");
        assert_eq!(config.proxy.addr.to_string(), "0.0.0.0:8000");
        assert_eq!(config.control.addr.to_string(), "127.0.0.1:8001");
        assert_eq!(config.metrics.addr.to_string(), "127.0.0.1:9100");
        assert_eq!(config.snapshot.poll_interval_ms, 2_000);
        assert_eq!(config.usage.batch_size, 500);
        assert_eq!(config.usage.flush_interval().as_millis(), 1_000);
        assert_eq!(
            config.store.target().expect("target"),
            kalgateway_store::StoreTarget::Local {
                path: "./kalgateway.db".into()
            }
        );
    }

    #[test]
    fn proxy_limits_are_optional_and_positive() {
        let defaults = super::ProxyConfig::default();
        assert_eq!(defaults.max_body_bytes.get(), 16 * 1024 * 1024);
        assert_eq!(defaults.max_response_bytes.get(), 16 * 1024 * 1024);
        assert!(!defaults.persistent_limits);
        assert!(defaults.max_in_flight.is_none());
        assert!(defaults.read_timeout_ms.is_none());
        for key in [
            "max_in_flight",
            "max_body_bytes",
            "max_response_bytes",
            "read_timeout_ms",
        ] {
            assert!(serde_yaml_ng::from_str::<super::ProxyConfig>(&format!("{key}: 0")).is_err());
        }
    }

    #[test]
    fn remote_url_requires_a_token() {
        let config: Config = serde_yaml_ng::from_str("store:\n  url: libsql://example.invalid\n")
            .expect("valid config");
        assert!(config.store.target().is_err());
    }

    #[test]
    fn poll_interval_has_a_floor() {
        let config: Config =
            serde_yaml_ng::from_str("store:\n  url: file:x.db\nsnapshot:\n  poll_interval_ms: 1\n")
                .expect("valid config");
        assert_eq!(config.snapshot.interval().as_millis(), 100);
    }

    #[test]
    fn telemetry_defaults_to_stdout_only() {
        let config: Config =
            serde_yaml_ng::from_str("store:\n  url: file:x.db\n").expect("valid config");
        assert!(config.telemetry.otlp.is_none());
    }

    #[test]
    fn parses_an_otlp_collector() {
        let config: Config = serde_yaml_ng::from_str(
            "store:\n  url: file:x.db\ntelemetry:\n  otlp:\n    endpoint: http://127.0.0.1:4318\n    protocol: http_protobuf\n    service_name: gateway\n    headers:\n      authorization: Bearer test\n",
        )
        .expect("valid config");
        let settings = config
            .telemetry
            .otlp
            .expect("otlp")
            .settings()
            .expect("settings");
        assert_eq!(settings.endpoint, "http://127.0.0.1:4318");
        assert_eq!(settings.protocol, OtlpProtocol::HttpProtobuf);
        assert_eq!(settings.service_name, "gateway");
        assert_eq!(
            settings.headers.get("authorization").map(String::as_str),
            Some("Bearer test")
        );
    }

    #[test]
    fn an_otlp_endpoint_must_be_a_url() {
        let config: Config = serde_yaml_ng::from_str(
            "store:\n  url: file:x.db\ntelemetry:\n  otlp:\n    endpoint: collector:4317\n",
        )
        .expect("valid config");
        assert!(config.telemetry.otlp.expect("otlp").settings().is_err());
    }

    #[test]
    fn an_unknown_otlp_protocol_is_rejected() {
        assert!(serde_yaml_ng::from_str::<Config>(
            "store:\n  url: file:x.db\ntelemetry:\n  otlp:\n    endpoint: http://x\n    protocol: carrier_pigeon\n"
        )
        .is_err());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(
            serde_yaml_ng::from_str::<Config>("store:\n  url: file:x.db\nnot_a_key: true\n")
                .is_err()
        );
    }
}

#[cfg(test)]
mod tuning_tests {
    use super::*;
    #[test]
    fn profiles_bound_workers_and_allow_explicit_overrides() {
        let edge: ProxyConfig = serde_yaml_ng::from_str("profile: edge").unwrap();
        assert_eq!(edge.workers(64), Some(2));
        assert_eq!(edge.idle_limit(), 8);
        let high: ProxyConfig = serde_yaml_ng::from_str(
            "profile: high_throughput\nworker_threads: 6\npool_max_idle_per_host: 50",
        )
        .unwrap();
        assert_eq!(high.workers(32), Some(6));
        assert_eq!(high.idle_limit(), 50);
        assert_eq!(ProxyConfig::default().workers(64), None);
    }
    #[test]
    fn dedicated_pool_and_backlog_are_opt_in_and_bounded() {
        let defaults = ProxyConfig::default();
        assert!(defaults.provider_pools.is_empty() && defaults.listen_backlog.is_none());
        let mut cfg: ProxyConfig = serde_yaml_ng::from_str(
            "listen_backlog: 1024\nprovider_pools:\n  gpu: {max_connecting: 4, max_idle: 8, prewarm: 3}"
        ).unwrap();
        assert!(cfg.validate().is_err());
        cfg.prewarm_provider_keys.push("gpu".into());
        cfg.validate().unwrap();
        cfg.provider_pools.get_mut("gpu").unwrap().prewarm = NonZeroU16::new(5);
        assert!(cfg.validate().is_err());
        for invalid in [
            "listen_backlog: 0",
            "provider_pools: {gpu: {max_connecting: 0}}",
        ] {
            assert!(serde_yaml_ng::from_str::<ProxyConfig>(invalid).is_err());
        }
    }
    #[test]
    fn reject_bad_windows_and_partial_queue_settings() {
        for settings in [
            "min: 2, initial: 1, max: 2",
            "min: 1, initial: 1, max: 2, queue_ms: 5",
        ] {
            let cfg: ProxyConfig = serde_yaml_ng::from_str(&format!(
                "upstreams:\n  gpu: {{{settings}, target_ms: 50}}"
            ))
            .unwrap();
            assert!(cfg.validate().is_err());
        }
    }
}
