//! Tracing setup for KalGateway.
//!
//! Logs always go to stdout in a readable format. When an OTLP endpoint is
//! configured, spans and log records are also exported over OpenTelemetry.
//! OTLP is the only exporter KalGateway ships; metrics stay on the Prometheus
//! endpoint.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_otlp::{
    LogExporter, SpanExporter, WithExportConfig, WithHttpConfig, WithTonicConfig,
};
use opentelemetry_sdk::logs::log_processor_with_async_runtime::BatchLogProcessor;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::runtime::Tokio;
use opentelemetry_sdk::trace::span_processor_with_async_runtime::BatchSpanProcessor;
use opentelemetry_sdk::trace::SdkTracerProvider;
use opentelemetry_sdk::Resource;
use tonic::metadata::{Ascii, MetadataKey, MetadataMap, MetadataValue};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt as fmt_layer, EnvFilter};

/// Transport used to reach the collector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtlpProtocol {
    /// gRPC over HTTP/2, usually port 4317.
    Grpc,
    /// Protobuf over HTTP, usually port 4318.
    HttpProtobuf,
}

impl OtlpProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            OtlpProtocol::Grpc => "grpc",
            OtlpProtocol::HttpProtobuf => "http_protobuf",
        }
    }
}

/// Where traces and logs are exported.
#[derive(Debug, Clone)]
pub struct OtlpSettings {
    /// Collector base URL, for example http://127.0.0.1:4317.
    pub endpoint: String,
    pub protocol: OtlpProtocol,
    /// Reported as the OpenTelemetry service.name resource attribute.
    pub service_name: String,
    /// Extra headers, for collectors that sit behind an authenticating proxy.
    pub headers: BTreeMap<String, String>,
}

/// Telemetry could not be set up.
///
/// Only configuration problems land here. A collector that is unreachable
/// while the gateway runs is not an error: the batch processors report it and
/// keep the request path moving.
#[derive(Debug)]
pub enum TelemetryError {
    Config(String),
    Exporter(String),
}

impl fmt::Display for TelemetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TelemetryError::Config(message) => write!(f, "telemetry configuration: {message}"),
            TelemetryError::Exporter(message) => write!(f, "OpenTelemetry exporter: {message}"),
        }
    }
}

impl std::error::Error for TelemetryError {}

/// The installed exporters, kept so they can be flushed before the process exits.
pub struct Telemetry {
    tracer: Option<SdkTracerProvider>,
    logger: Option<SdkLoggerProvider>,
}

impl Telemetry {
    /// True when OpenTelemetry export is installed.
    pub fn exporting(&self) -> bool {
        self.tracer.is_some()
    }

    /// Flush what is queued and shut the exporters down. Safe to call twice.
    pub fn shutdown(&mut self) {
        if let Some(provider) = self.tracer.take() {
            if let Err(err) = provider.shutdown() {
                eprintln!("kalgateway: flushing spans failed: {err}");
            }
        }
        if let Some(provider) = self.logger.take() {
            if let Err(err) = provider.shutdown() {
                eprintln!("kalgateway: flushing log records failed: {err}");
            }
        }
    }
}

impl Drop for Telemetry {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Install the tracing subscriber.
///
/// The KALGATEWAY_LOG variable overrides the configured level. Without `otlp`
/// the gateway only writes to stdout; with it, spans and log records are also
/// exported over OTLP.
pub fn init_tracing(
    default_level: &str,
    otlp: Option<OtlpSettings>,
) -> Result<Telemetry, TelemetryError> {
    let filter =
        EnvFilter::try_from_env("KALGATEWAY_LOG").unwrap_or_else(|_| EnvFilter::new(default_level));
    let stdout = fmt_layer::layer().with_target(false);

    let Some(settings) = otlp else {
        tracing_subscriber::registry()
            .with(filter)
            .with(stdout)
            .init();
        return Ok(Telemetry {
            tracer: None,
            logger: None,
        });
    };

    if tokio::runtime::Handle::try_current().is_err() {
        return Err(TelemetryError::Config(
            "OpenTelemetry export must be set up inside the Tokio runtime".to_string(),
        ));
    }

    let resource = Resource::builder()
        .with_service_name(settings.service_name.clone())
        .build();
    let spans = span_exporter(&settings)?;
    let records = log_exporter(&settings)?;

    // Batching runs on the gateway runtime, which is where the exporters'
    // HTTP or gRPC client has a reactor.
    let span_processor = BatchSpanProcessor::builder(spans, Tokio).build();
    let log_processor = BatchLogProcessor::builder(records, Tokio).build();

    let tracer_provider = SdkTracerProvider::builder()
        .with_resource(resource.clone())
        .with_span_processor(span_processor)
        .build();
    let logger_provider = SdkLoggerProvider::builder()
        .with_resource(resource)
        .with_log_processor(log_processor)
        .build();

    let otel_spans =
        tracing_opentelemetry::layer().with_tracer(tracer_provider.tracer("kalgateway"));
    let otel_records = OpenTelemetryTracingBridge::new(&logger_provider);

    tracing_subscriber::registry()
        .with(filter)
        .with(stdout)
        .with(otel_spans)
        .with(otel_records)
        .init();

    Ok(Telemetry {
        tracer: Some(tracer_provider),
        logger: Some(logger_provider),
    })
}

fn span_exporter(settings: &OtlpSettings) -> Result<SpanExporter, TelemetryError> {
    match settings.protocol {
        OtlpProtocol::Grpc => SpanExporter::builder()
            .with_tonic()
            .with_endpoint(settings.endpoint.clone())
            .with_metadata(metadata_map(&settings.headers)?)
            .build(),
        OtlpProtocol::HttpProtobuf => SpanExporter::builder()
            .with_http()
            .with_endpoint(signal_url(&settings.endpoint, "/v1/traces")?)
            .with_headers(header_map(&settings.headers))
            .build(),
    }
    .map_err(|err| TelemetryError::Exporter(err.to_string()))
}

fn log_exporter(settings: &OtlpSettings) -> Result<LogExporter, TelemetryError> {
    match settings.protocol {
        OtlpProtocol::Grpc => LogExporter::builder()
            .with_tonic()
            .with_endpoint(settings.endpoint.clone())
            .with_metadata(metadata_map(&settings.headers)?)
            .build(),
        OtlpProtocol::HttpProtobuf => LogExporter::builder()
            .with_http()
            .with_endpoint(signal_url(&settings.endpoint, "/v1/logs")?)
            .with_headers(header_map(&settings.headers))
            .build(),
    }
    .map_err(|err| TelemetryError::Exporter(err.to_string()))
}

/// The OTLP HTTP exporter posts to exactly the URL it is given, so the signal
/// path is added here: a collector base URL such as http://127.0.0.1:4318
/// becomes http://127.0.0.1:4318/v1/traces.
fn signal_url(endpoint: &str, signal: &str) -> Result<String, TelemetryError> {
    let base = endpoint.trim_end_matches('/');
    for known in ["/v1/traces", "/v1/logs", "/v1/metrics"] {
        if base.ends_with(known) {
            return Err(TelemetryError::Config(format!(
                "telemetry.otlp.endpoint is the collector base URL; the {known} path is added automatically"
            )));
        }
    }
    Ok(format!("{base}{signal}"))
}

fn header_map(headers: &BTreeMap<String, String>) -> HashMap<String, String> {
    headers
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// gRPC carries headers as metadata: lower-case ASCII keys, printable values.
fn metadata_map(headers: &BTreeMap<String, String>) -> Result<MetadataMap, TelemetryError> {
    let mut metadata = MetadataMap::new();
    for (name, value) in headers {
        let key = name.parse::<MetadataKey<Ascii>>().map_err(|_| {
            TelemetryError::Config(format!(
                "telemetry.otlp.headers: {name} is not a valid gRPC metadata key"
            ))
        })?;
        let value = MetadataValue::try_from(value.as_str()).map_err(|_| {
            TelemetryError::Config(format!(
                "telemetry.otlp.headers: the value of {name} cannot be sent as gRPC metadata"
            ))
        })?;
        metadata.insert(key, value);
    }
    Ok(metadata)
}

#[cfg(test)]
mod tests {
    use super::{
        log_exporter, signal_url, span_exporter, OtlpProtocol, OtlpSettings, TelemetryError,
    };

    fn settings(protocol: OtlpProtocol, headers: &[(&str, &str)]) -> OtlpSettings {
        OtlpSettings {
            endpoint: "http://127.0.0.1:4317".to_string(),
            protocol,
            service_name: "kalgateway-test".to_string(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        }
    }

    // The gRPC exporter opens a channel, so it must be built inside a runtime,
    // as it always is in the gateway.
    #[tokio::test]
    async fn both_transports_build_without_a_collector() {
        for protocol in [OtlpProtocol::Grpc, OtlpProtocol::HttpProtobuf] {
            let settings = settings(protocol, &[("authorization", "Bearer test")]);
            span_exporter(&settings).expect("span exporter");
            log_exporter(&settings).expect("log exporter");
        }
    }

    #[test]
    fn the_signal_path_is_added_to_a_base_url() {
        assert_eq!(
            signal_url("http://127.0.0.1:4318", "/v1/traces").expect("url"),
            "http://127.0.0.1:4318/v1/traces"
        );
        assert_eq!(
            signal_url("https://otel.example.com/collector/", "/v1/logs").expect("url"),
            "https://otel.example.com/collector/v1/logs"
        );
    }

    #[test]
    fn an_endpoint_that_already_names_a_signal_is_rejected() {
        let err = match signal_url("http://127.0.0.1:4318/v1/traces", "/v1/traces") {
            Err(err) => err,
            Ok(url) => panic!("a signal URL must be rejected, got {url}"),
        };
        assert!(matches!(err, TelemetryError::Config(_)), "{err}");
    }

    #[test]
    fn a_header_that_grpc_cannot_carry_is_a_configuration_error() {
        let settings = settings(OtlpProtocol::Grpc, &[("x-key", "line one\nline two")]);
        let err = match span_exporter(&settings) {
            Err(err) => err,
            Ok(_) => panic!("a header gRPC cannot carry must be rejected"),
        };
        assert!(matches!(err, TelemetryError::Config(_)), "{err}");
    }
}
