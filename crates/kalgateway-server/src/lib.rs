//! The KalGateway gateway: wiring for the proxy, control and metrics listeners.

mod admission;
pub mod app;
pub mod config;
pub mod console;
pub mod monitor;
pub mod poller;

use std::sync::Arc;

use anyhow::Context;
use kalgateway_core::SnapshotHandle;
use kalgateway_crypto::MasterKey;
use kalgateway_obs::{Metrics, Telemetry};
use kalgateway_runtime::RuntimeHandle;
use kalgateway_store::{KalStore, LibsqlStore};
use kalgateway_usage::UsageRecorder;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{info, warn};

use app::AppState;
use config::Config;

/// Environment variable holding the control API bearer token.
pub const ADMIN_TOKEN_ENV: &str = "KALGATEWAY_ADMIN_TOKEN";

/// Open the store and bring its schema up to date.
pub async fn open_store(config: &Config) -> anyhow::Result<Arc<dyn KalStore>> {
    let store = LibsqlStore::open(&config.store.target()?)
        .await
        .context("opening the store")?;
    let store: Arc<dyn KalStore> = Arc::new(store);
    let schema_version = store.migrate().await.context("applying store migrations")?;
    info!(schema_version, "store ready");
    Ok(store)
}

/// Load the master key, if one is configured.
pub fn master_key_from_env() -> Option<MasterKey> {
    match MasterKey::from_env() {
        Ok(key) => Some(key),
        Err(err) => {
            warn!(error = %err, "provider secrets stay sealed; no upstream can be called");
            None
        }
    }
}

async fn bind_proxy(config: &config::ProxyConfig) -> std::io::Result<TcpListener> {
    use tokio::net::TcpSocket;
    let Some(backlog) = config.listen_backlog else {
        return TcpListener::bind(config.addr).await;
    };
    let socket = if config.addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(config.addr)?;
    socket.listen(u32::from(backlog.get()))
}

/// Build the state, load the first runtime and serve until shutdown.
pub async fn run(config: Config, mut telemetry: Telemetry) -> anyhow::Result<()> {
    let store = open_store(&config).await?;
    let master_key = master_key_from_env();
    let metrics = Arc::new(Metrics::new(env!("CARGO_PKG_VERSION")));
    let retention = match (config.usage.retention_days, config.usage.summary_days) {
        (None, None) => None,
        (Some(raw), Some(daily)) if daily >= raw && daily.get() <= 36500 => {
            Some((raw.get(), daily.get()))
        }
        _ => anyhow::bail!(
            "set both usage.retention_days and usage.summary_days with 1 <= retention_days <= summary_days <= 36500"
        ),
    };
    let usage = match &config.usage.journal_dir {
        Some(path) => UsageRecorder::journaled(
            store.clone(),
            config.usage.batch_size,
            config.usage.flush_interval(),
            path,
        )
        .context("opening usage journal")?,
        None => UsageRecorder::with_queue_wait(
            store.clone(),
            config.usage.batch_size,
            config.usage.flush_interval(),
            kalgateway_usage::DEFAULT_QUEUE_CAPACITY,
            std::time::Duration::from_millis(
                config.usage.queue_wait_ms.map_or(0, |n| u64::from(n.get())),
            ),
        ),
    };
    let admin_token = std::env::var(ADMIN_TOKEN_ENV)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let access = kalgateway_admin::Access::load(&config.control.identities, admin_token.as_deref())
        .map_err(anyhow::Error::msg)?;
    let mut app = AppState::configured(
        store,
        SnapshotHandle::default(),
        RuntimeHandle::default(),
        metrics,
        master_key,
        config.proxy.clone(),
    )
    .with_usage(usage.clone());
    app.monitor = monitor::Monitor::configure(&config, admin_token.as_deref(), &usage)?;
    let state = Arc::new(app);

    poller::poll_once(&state).await;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });
    if retention.is_some() || config.proxy.persistent_limits {
        tokio::spawn(maintain(
            state.store.clone(),
            retention,
            config.proxy.persistent_limits,
            shutdown_rx.clone(),
        ));
    }
    tokio::spawn(poller::run(
        state.clone(),
        config.snapshot.interval(),
        shutdown_rx.clone(),
    ));

    let proxy_listener = bind_proxy(&config.proxy)
        .await
        .with_context(|| format!("binding the proxy listener on {}", config.proxy.addr))?;
    let metrics_listener = TcpListener::bind(config.metrics.addr)
        .await
        .with_context(|| format!("binding the metrics listener on {}", config.metrics.addr))?;
    if !config.metrics.addr.ip().is_loopback() {
        warn!(
            addr = %config.metrics.addr,
            "the metrics listener is unauthenticated; keep it on loopback or a private network"
        );
    }

    // Prime the same pool that serves each key. Only named destinations receive an
    // unauthenticated HEAD, with no provider headers, credentials or redirects.
    let mut warmed = std::collections::BTreeSet::new();
    for name in &config.proxy.prewarm_provider_keys {
        if !warmed.insert(name) {
            continue;
        }
        if let Some(key) = state.runtime.load().provider_keys.get(name) {
            if let Ok(url) = reqwest::Url::parse(&key.base_url) {
                if !url.username().is_empty() || url.password().is_some() || url.query().is_some() {
                    continue;
                }
                let count = config
                    .proxy
                    .provider_pools
                    .get(name)
                    .and_then(|p| p.prewarm)
                    .map_or(1, |n| n.get());
                for _ in 0..count {
                    let client = state.clients.get(name).unwrap_or(&state.client).clone();
                    let request = client
                        .head(url.clone())
                        .timeout(std::time::Duration::from_secs(2));
                    tokio::spawn(async move {
                        let _ = request.send().await;
                    });
                }
            }
        }
    }
    let proxy = axum::serve(proxy_listener, app::proxy_router(state.clone()))
        .with_graceful_shutdown(wait_for_shutdown(shutdown_rx.clone()));
    let ops = axum::serve(metrics_listener, app::metrics_router(state.clone()))
        .with_graceful_shutdown(wait_for_shutdown(shutdown_rx.clone()));
    info!(
        proxy = %config.proxy.addr,
        metrics = %config.metrics.addr,
        otlp = telemetry.exporting(),
        "kalgateway listening"
    );

    if state.monitor.is_some() {
        tokio::spawn(monitor::run(state.clone(), shutdown_rx.clone()));
    }
    if !access.is_empty() {
        let control_listener = TcpListener::bind(config.control.addr)
            .await
            .with_context(|| format!("binding the control listener on {}", config.control.addr))?;
        info!(control = %config.control.addr, "control API listening");
        let control = axum::serve(
            control_listener,
            app::control_router_with_access(state, access),
        )
        .with_graceful_shutdown(wait_for_shutdown(shutdown_rx));
        tokio::try_join!(proxy, ops, control).context("serving")?;
    } else {
        warn!(
            env = ADMIN_TOKEN_ENV,
            "the control API is disabled because no control credentials are set"
        );
        tokio::try_join!(proxy, ops).context("serving")?;
    }

    usage.shutdown().await;
    telemetry.shutdown();
    info!("kalgateway stopped");
    Ok(())
}

async fn maintain(
    store: Arc<dyn KalStore>,
    retention: Option<(u32, u32)>,
    limits: bool,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _=shutdown.changed()=>break,
            _=tick.tick()=>{}
        }
        let now = jiff::Timestamp::now().as_second();
        if limits {
            if let Err(error) = store.expire_windows(now / 60 - 2).await {
                warn!(%error,"limit window cleanup failed");
            }
        }
        if let Some((raw, daily)) = retention {
            let cutoff = |days: u32| {
                jiff::Timestamp::from_second(now - i64::from(days) * 86400)
                    .expect("bounded retention")
                    .to_string()[..10]
                    .to_owned()
            };
            let (raw, daily) = (cutoff(raw), cutoff(daily));
            while !*shutdown.borrow() {
                match store.compact_usage(&raw, &daily).await {
                    Ok(1000) => tokio::task::yield_now().await,
                    Ok(_) => break,
                    Err(error) => {
                        warn!(%error,"usage compaction failed");
                        break;
                    }
                }
            }
        }
    }
}

async fn wait_for_shutdown(mut shutdown: watch::Receiver<bool>) {
    loop {
        if *shutdown.borrow_and_update() {
            return;
        }
        if shutdown.changed().await.is_err() {
            return;
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("install the ctrl-c handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install the SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("shutdown signal received");
}

#[cfg(test)]
mod listener_tests {
    use super::*;

    #[tokio::test]
    async fn explicit_proxy_backlog_accepts_connections() {
        let cfg: config::ProxyConfig =
            serde_yaml_ng::from_str("addr: 127.0.0.1:0\nlisten_backlog: 1024").unwrap();
        let listener = bind_proxy(&cfg).await.unwrap();
        let (client, server) = tokio::join!(
            tokio::net::TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        assert_eq!(client.unwrap().local_addr().unwrap(), server.unwrap().1);
    }
}
