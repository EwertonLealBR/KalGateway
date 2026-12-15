use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kalgateway_obs::PollOutcome;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use crate::app::AppState;

/// Reload configuration when the store revision has moved.
pub async fn poll_once(state: &AppState) {
    let started = Instant::now();
    match state.store.revision().await {
        Ok(revision) => {
            state.metrics.store_healthy.set(1);
            state
                .metrics
                .store_polls
                .get_or_create(&PollOutcome { outcome: "ok" })
                .inc();

            if revision != state.runtime.load().revision {
                reload(state, revision).await;
            } else {
                state.ready.store(true, Ordering::Relaxed);
            }
        }
        Err(err) => {
            state.metrics.store_healthy.set(0);
            state
                .metrics
                .store_polls
                .get_or_create(&PollOutcome { outcome: "error" })
                .inc();
            warn!(error = %err, "store poll failed");
        }
    }
    state
        .metrics
        .store_poll_duration_seconds
        .observe(started.elapsed().as_secs_f64());
}

async fn reload(state: &AppState, revision: u64) {
    match kalgateway_runtime::build_at_revision(
        state.store.as_ref(),
        state.master_key.as_ref(),
        revision,
    )
    .await
    {
        Ok((runtime, snapshot)) => {
            state
                .metrics
                .snapshot_resources
                .set(snapshot.total() as u64);
            state.snapshot.store(snapshot);
            let models = runtime.models.len();
            let caller_keys = runtime.caller_keys.len();
            let warnings = runtime.warnings.len();
            state.runtime.store(runtime);
            state.metrics.snapshot_revision.set(revision);
            state.metrics.snapshot_reloads.inc();
            state.ready.store(true, Ordering::Relaxed);
            info!(
                revision,
                models, caller_keys, warnings, "configuration reloaded"
            );
        }
        Err(err) => {
            state.metrics.snapshot_reload_errors.inc();
            warn!(error = %err, revision, "runtime reload failed; keeping the previous configuration");
        }
    }
}

/// Poll until the shutdown signal is set.
pub async fn run(state: Arc<AppState>, interval: Duration, mut shutdown: watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => poll_once(&state).await,
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow_and_update() {
                    break;
                }
            }
        }
    }
    info!("snapshot poller stopped");
}
