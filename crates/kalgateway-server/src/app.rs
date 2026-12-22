use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::admission::Admission;
use crate::config::ProxyConfig;
use crate::console::ConsoleState;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use kalgateway_admin::AdminState;
use kalgateway_cache::Cache;
use kalgateway_core::{ResourceKind, SnapshotHandle};
use kalgateway_crypto::MasterKey;
use kalgateway_limits::Limiter;
use kalgateway_obs::Metrics;
use kalgateway_proxy::ProxyState;
use kalgateway_router::Router as TargetRouter;
use kalgateway_runtime::RuntimeHandle;
use kalgateway_store::KalStore;
use kalgateway_usage::UsageRecorder;
use serde_json::{json, Map};

/// State shared by every listener.
pub struct AppState {
    pub store: Arc<dyn KalStore>,
    pub snapshot: SnapshotHandle,
    pub runtime: RuntimeHandle,
    pub metrics: Arc<Metrics>,
    pub master_key: Option<MasterKey>,
    pub client: reqwest::Client,
    pub(crate) clients: Arc<std::collections::BTreeMap<String, reqwest::Client>>,
    pub(crate) proxy_config: ProxyConfig,
    pub(crate) upstreams: Arc<kalgateway_proxy::upstream::Upstreams>,
    pub(crate) access: Arc<kalgateway_proxy::access::AccessLog>,
    pub(crate) admission: Option<Admission>,
    pub(crate) monitor: Option<Arc<crate::monitor::Monitor>>,
    pub ready: AtomicBool,
    /// Target order and cooldowns for routing models.
    pub router: Arc<TargetRouter>,
    /// Per-key request and token windows.
    pub limiter: Arc<Limiter>,
    /// None until a usage recorder is attached.
    pub usage: Option<Arc<UsageRecorder>>,
    /// Answers kept for models that name a cache policy.
    pub cache: Arc<Cache>,
}

pub type SharedState = Arc<AppState>;

impl AppState {
    pub fn new(
        store: Arc<dyn KalStore>,
        snapshot: SnapshotHandle,
        runtime: RuntimeHandle,
        metrics: Arc<Metrics>,
        master_key: Option<MasterKey>,
    ) -> Self {
        Self::configured(
            store,
            snapshot,
            runtime,
            metrics,
            master_key,
            ProxyConfig::default(),
        )
    }

    pub fn configured(
        store: Arc<dyn KalStore>,
        snapshot: SnapshotHandle,
        runtime: RuntimeHandle,
        metrics: Arc<Metrics>,
        master_key: Option<MasterKey>,
        proxy_config: ProxyConfig,
    ) -> Self {
        let admission = proxy_config
            .max_in_flight
            .map(|n| Admission::new(n, metrics.clone()));
        let build = |pool: Option<&crate::config::ProviderPool>| {
            let mut builder = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .pool_max_idle_per_host(
                    pool.and_then(|p| p.max_idle)
                        .map_or_else(|| proxy_config.idle_limit(), |n| usize::from(n.get())),
                )
                .pool_idle_timeout(proxy_config.idle_timeout())
                .tcp_nodelay(true)
                .connect_timeout(Duration::from_secs(10));
            if !proxy_config.http2 {
                builder = builder.http1_only();
            } else if proxy_config.profile == crate::config::Profile::HighThroughput {
                builder = builder
                    .http2_adaptive_window(true)
                    .http2_keep_alive_interval(Duration::from_secs(30))
                    .http2_keep_alive_while_idle(false);
            }
            if let Some(ms) = proxy_config.read_timeout_ms {
                builder = builder.read_timeout(Duration::from_millis(ms.get()));
            }
            if let Some(pool) = pool {
                // Only dials acquire a slot. Idle reuse and multiplexed requests bypass it.
                builder = builder.connector_layer(tower::limit::ConcurrencyLimitLayer::new(
                    usize::from(pool.max_connecting.get()),
                ));
            }
            builder
                .build()
                .expect("the HTTP client can be built with default TLS settings")
        };
        let client = build(None);
        let clients = Arc::new(
            proxy_config
                .provider_pools
                .iter()
                .map(|(name, pool)| (name.clone(), build(Some(pool))))
                .collect(),
        );
        Self {
            store,
            snapshot,
            runtime,
            metrics,
            master_key,
            client,
            clients,
            admission,
            monitor: None,
            upstreams: Arc::new(kalgateway_proxy::upstream::Upstreams::new(
                &proxy_config.upstreams,
            )),
            access: Arc::new(kalgateway_proxy::access::AccessLog::new(
                proxy_config.access_log_every,
            )),
            proxy_config,
            ready: AtomicBool::new(false),
            router: Arc::new(TargetRouter::new()),
            limiter: Arc::new(Limiter::new()),
            usage: None,
            cache: Arc::new(Cache::new()),
        }
    }

    /// Attach the usage recorder the proxy queues events to.
    pub fn with_usage(mut self, usage: Arc<UsageRecorder>) -> Self {
        self.usage = Some(usage);
        self
    }
}

/// Client-facing listener: the OpenAI-compatible proxy plus health endpoints.
pub fn proxy_router(state: SharedState) -> Router {
    let proxy = inference_routes(&state, false);
    Router::new()
        .route("/", get(root))
        .route("/livez", get(livez))
        .route("/readyz", get(readyz))
        .with_state(state)
        .merge(proxy)
}

fn inference_routes(state: &SharedState, playground: bool) -> Router {
    let build = if playground {
        kalgateway_proxy::playground_router
    } else {
        kalgateway_proxy::router_with_body_limit
    };
    let mut proxy = build(
        Arc::new(ProxyState {
            upstreams: state.upstreams.clone(),
            access: state.access.clone(),
            max_body_bytes: state.proxy_config.max_body_bytes.get(),
            max_response_bytes: state.proxy_config.max_response_bytes.get(),
            persistent_limits: state.proxy_config.persistent_limits,
            store: state.store.clone(),
            runtime: state.runtime.clone(),
            client: state.client.clone(),
            clients: state.clients.clone(),
            metrics: state.metrics.clone(),
            router: state.router.clone(),
            limiter: state.limiter.clone(),
            usage: state.usage.clone(),
            cache: state.cache.clone(),
        }),
        state.proxy_config.max_body_bytes.get(),
    );
    if let Some(admission) = &state.admission {
        proxy = admission.apply(proxy);
    }
    if let Some(monitor) = &state.monitor {
        proxy = monitor.observe(proxy);
    }
    proxy
}

/// Control listener: the admin API behind a bearer token.
pub fn control_router(state: SharedState, admin_token: String) -> Router {
    control_router_with_access(state, kalgateway_admin::Access::legacy(&admin_token))
}

pub fn control_router_with_access(state: SharedState, access: kalgateway_admin::Access) -> Router {
    let access = Arc::new(access);
    let admin = kalgateway_admin::router(Arc::new(AdminState {
        store: state.store.clone(),
        master_key: state.master_key.clone(),
        access: access.clone(),
    }));
    let playground = inference_routes(&state, true);
    let monitor = crate::monitor::routes(state.clone(), access.clone());
    let console = crate::console::router(ConsoleState {
        app: state.clone(),
        access,
    });
    Router::new()
        .route("/livez", get(livez))
        .with_state(state)
        .merge(admin)
        .merge(console)
        .nest("/console-api", playground)
        .merge(monitor)
}

/// Operational listener: metrics and status. It is unauthenticated, so keep it
/// on loopback or a private network.
pub fn metrics_router(state: SharedState) -> Router {
    Router::new()
        .route("/metrics", get(metrics))
        .route("/status/config", get(status_config))
        .route("/status/ready", get(readyz))
        .with_state(state)
}

async fn root() -> String {
    format!("kalgateway {}", env!("CARGO_PKG_VERSION"))
}

async fn livez() -> &'static str {
    "ok"
}

async fn readyz(State(state): State<SharedState>) -> Response {
    if state.ready.load(Ordering::Relaxed) {
        (StatusCode::OK, "ready").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "not ready").into_response()
    }
}

async fn metrics(State(state): State<SharedState>) -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
        )],
        state.metrics.encode_text(),
    )
}

/// The loaded configuration, as /status/config and the console report it.
pub async fn status_value(state: &SharedState) -> serde_json::Value {
    let snapshot = state.snapshot.load();
    let runtime = state.runtime.load();

    let mut resources = Map::new();
    for kind in ResourceKind::ALL {
        resources.insert(kind.as_str().to_string(), json!(snapshot.count(kind)));
    }

    let schema_version = state.store.schema_version().await.unwrap_or(0);

    json!({
        "service": "kalgateway",
        "version": env!("CARGO_PKG_VERSION"),
        "ready": state.ready.load(Ordering::Relaxed),
        "snapshot": {
            "revision": snapshot.revision(),
            "loaded_at": snapshot.loaded_at(),
            "resources": resources,
        },
        "runtime": {
            "revision": runtime.revision,
            "loaded_at": runtime.loaded_at,
            "models": runtime.models.len(),
            "routes": runtime.routes.len(),
            "provider_keys": runtime.provider_keys.len(),
            "caller_keys": runtime.caller_keys.values().filter(|key| key.is_active()).count(),
            "limit_policies": runtime.limit_policies.len(),
            "guardrails": runtime.guardrails.len(),
            "cache_policies": runtime.cache_policies.len(),
            "cached_answers": state.cache.len(),
            "warnings": runtime.warnings,
        },
        "proxy": {
            "profile":state.proxy_config.profile,
            "listen_backlog": state.proxy_config.listen_backlog,
            "dedicated_pools": state.clients.len(),
            "upstreams":state.upstreams.summary(),
            "access_log_every":state.proxy_config.access_log_every,
            "access_logs_dropped":state.access.dropped(),
            "persistent_limits":state.proxy_config.persistent_limits,
            "max_response_bytes":state.proxy_config.max_response_bytes.get(),
            "max_body_bytes": state.proxy_config.max_body_bytes,
            "read_timeout_ms": state.proxy_config.read_timeout_ms,
            "max_in_flight": state.proxy_config.max_in_flight,
            "in_flight": state.admission.as_ref().map(Admission::active),
            "overloaded": state.metrics.overloaded.get(),
        },
        "usage": {
            "recording": state.usage.is_some(),
            "journal_pending":state.usage.as_ref().and_then(|u|u.journal_pending()),
            "written": state.usage.as_ref().map_or(0, |usage| usage.written()),
            "dropped": state.usage.as_ref().map_or(0, |usage| usage.dropped()),
        },
        "store": {
            "healthy": state.metrics.store_healthy.get() == 1,
            "schema_version": schema_version,
        },
    })
}

async fn status_config(State(state): State<SharedState>) -> Json<serde_json::Value> {
    Json(status_value(&state).await)
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use kalgateway_store::{LibsqlStore, StoreTarget};
    use tokio::{net::TcpListener, time::timeout};

    #[tokio::test]
    async fn a_stalled_dial_holds_only_its_own_pool_slot_until_cancellation() {
        let store = LibsqlStore::open(&StoreTarget::Local {
            path: ":memory:".into(),
        })
        .await
        .unwrap();
        let config = serde_yaml_ng::from_str(
            "provider_pools:\n  a: {max_connecting: 1}\n  b: {max_connecting: 1}",
        )
        .unwrap();
        let state = AppState::configured(
            Arc::new(store),
            SnapshotHandle::default(),
            RuntimeHandle::default(),
            Arc::new(Metrics::new("test")),
            None,
            config,
        );
        // Accept TCP but never finish TLS, keeping the connector busy.
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/", server.local_addr().unwrap());
        let dial = |name: &str| tokio::spawn(state.clients[name].get(&url).send());
        let accept = || timeout(Duration::from_secs(2), server.accept());
        let first = dial("a");
        let _a = accept().await.unwrap().unwrap();
        let second = dial("a");
        assert!(timeout(Duration::from_millis(75), server.accept())
            .await
            .is_err());
        let other = dial("b");
        let _b = accept().await.unwrap().unwrap();
        first.abort();
        let _again = accept().await.unwrap().unwrap();
        second.abort();
        other.abort();
    }
}
