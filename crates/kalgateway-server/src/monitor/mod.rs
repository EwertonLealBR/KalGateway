//! Optional, node-local AI Gateway Scope and Watch. Only bounded aggregates enter history.
mod advice;
mod http;
mod trends;
mod watch;

use std::sync::{atomic::Ordering, Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::SharedState;
use crate::config::Config;
use advice::Advisor;
use anyhow::ensure;
use axum::{
    extract::{Request, State},
    middleware::{from_fn_with_state, Next},
    Router,
};
use jiff::Timestamp;
use kalgateway_usage::{UsageRecorder, UsageTotals};
use serde::Deserialize;
use serde_json::{json, Value};
use trends::{History, Traffic};
use watch::{Incident, Watch};

pub(crate) use http::routes;
pub use watch::WatchConfig;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScopeConfig {
    pub enabled: bool,
    pub node: Option<String>,
}

#[derive(Default)]
struct Data {
    history: History,
    watch: Watch,
    calls: u32,
}

pub(crate) struct Monitor {
    node: String,
    scope_token: Option<String>,
    config: WatchConfig,
    advisor: Option<Advisor>,
    traffic: Traffic,
    totals: Arc<UsageTotals>,
    data: Mutex<Data>,
}

fn secret(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn minute() -> i64 {
    Timestamp::now().as_second().div_euclid(60)
}
fn utc(minute: i64) -> String {
    Timestamp::from_second(minute * 60)
        .expect("valid UTC minute")
        .to_string()
}

impl Monitor {
    pub(crate) fn configure(
        config: &Config,
        admin: Option<&str>,
        usage: &UsageRecorder,
    ) -> anyhow::Result<Option<Arc<Self>>> {
        if !config.scope.enabled && !config.watch.enabled {
            return Ok(None);
        }
        ensure!(
            admin.is_some() || !config.control.identities.is_empty(),
            "Scope and Watch need an authenticated control listener"
        );
        let scope_token = if config.scope.enabled {
            let token = secret("KALGATEWAY_SCOPE_TOKEN")
                .ok_or_else(|| anyhow::anyhow!("set KALGATEWAY_SCOPE_TOKEN for Scope"))?;
            ensure!(
                token.len() >= 16
                    && Some(token.as_str()) != admin
                    && Some(&token) != secret("KALGATEWAY_MASTER_KEY").as_ref(),
                "use a dedicated Scope token of at least 16 bytes"
            );
            Some(token)
        } else {
            None
        };
        ensure!(
            config
                .scope
                .node
                .as_ref()
                .is_none_or(|n| !n.trim().is_empty() && n.len() <= 80),
            "scope.node must be 1 to 80 bytes"
        );
        config.watch.validate()?;
        let advisor = if config.watch.enabled {
            config
                .watch
                .explanation
                .clone()
                .map(|c| {
                    let key = secret("KALGATEWAY_WATCH_API_KEY");
                    ensure!(
                        key.is_none()
                            || (key.as_deref() != admin
                                && key != scope_token
                                && key != secret("KALGATEWAY_MASTER_KEY")),
                        "Watch needs a dedicated provider key"
                    );
                    Advisor::new(c, key, config.proxy.addr.port())
                })
                .transpose()?
        } else {
            None
        };
        Ok(Some(Arc::new(Self {
            node: config
                .scope
                .node
                .clone()
                .unwrap_or_else(|| "local".to_string()),
            scope_token,
            config: config.watch.clone(),
            advisor,
            traffic: Traffic::default(),
            totals: usage.enable_totals(),
            data: Mutex::default(),
        })))
    }

    pub fn features(&self) -> Value {
        json!({"scope":self.scope_token.is_some(),"watch":self.config.enabled,
               "window_minutes":self.config.window_minutes})
    }

    pub fn observe(self: &Arc<Self>, router: Router) -> Router {
        router.route_layer(from_fn_with_state(
            self.clone(),
            |State(m): State<Arc<Self>>, req: Request, next: Next| async move {
                if m.advisor
                    .as_ref()
                    .is_some_and(|advisor| advisor.sent(req.headers()))
                {
                    return axum::response::IntoResponse::into_response(
                        axum::http::StatusCode::LOOP_DETECTED,
                    );
                }
                let start = Instant::now();
                let response = next.run(req).await;
                m.traffic.observe(
                    response.status().as_u16(),
                    start.elapsed().as_micros() as u64,
                );
                response
            },
        ))
    }

    fn summary(&self, state: &SharedState) -> Value {
        let data = self.data.lock().unwrap();
        json!({"node":self.node,"ready":state.ready.load(Ordering::Relaxed),"revision":state.runtime.load().revision,
            "store_healthy":state.metrics.store_healthy.get()==1,
            "max_in_flight":state.proxy_config.max_in_flight,"in_flight":state.admission.as_ref().map(|a|a.active()),
            "upstreams":state.upstreams.summary(),"access_logs_dropped":state.access.dropped(),
            "usage_recording":state.usage.is_some(),"usage_dropped":state.usage.as_ref().map(|u|u.dropped()),
            "last_complete_minute_end":data.history.latest(),
            "sampled_at":Timestamp::now().to_string()})
    }

    fn tick(&self, state: &SharedState, end: i64) -> Vec<Incident> {
        let counts = self.traffic.snapshot(state, &self.totals);
        let mut data = self.data.lock().unwrap();
        data.history.sample(end, counts);
        if !self.config.enabled {
            return vec![];
        }
        let width = self.config.window_minutes;
        let pair =
            data.history
                .compare(end, width, self.config.min_requests, state.usage.is_some());
        let warmed = data
            .history
            .first
            .is_some_and(|start| end - start >= width as i64);
        let opened = data.watch.evaluate(
            &self.config,
            &pair,
            end,
            warmed,
            state.runtime.load().revision,
        );
        let Some(advisor) = &self.advisor else {
            return vec![];
        };
        let mut queued = vec![];
        for incident in opened {
            let status = match advisor.reserve(incident.rule.signal, &mut data.calls) {
                Ok(()) => {
                    queued.push(incident.clone());
                    "pending"
                }
                Err(status) => status,
            };
            if let Some(i) = data
                .watch
                .incidents
                .iter_mut()
                .find(|i| i.id == incident.id)
            {
                i.advice_status = status;
            }
        }
        queued
    }

    async fn explain(&self, incident: Incident) {
        let Some(advisor) = &self.advisor else { return };
        let advice = advisor.explain(&incident).await;
        let mut data = self.data.lock().unwrap();
        if let Some(i) = data
            .watch
            .incidents
            .iter_mut()
            .find(|i| i.id == incident.id)
        {
            i.advice_status = if advice.is_some() {
                "available"
            } else {
                "unavailable"
            };
            i.advice = advice;
        }
    }
}

pub(crate) async fn run(state: SharedState, mut stop: tokio::sync::watch::Receiver<bool>) {
    let monitor = state.monitor.as_ref().unwrap();
    let mut workers = tokio::task::JoinSet::new();
    loop {
        let now = Timestamp::now().as_millisecond();
        let delay = Duration::from_millis((60_000 - now.rem_euclid(60_000)) as u64);
        tokio::select! {
            _ = stop.changed() => break,
            _ = workers.join_next(), if !workers.is_empty() => {},
            _ = tokio::time::sleep(delay) => {
                // A late wake after suspension is not a clean minute boundary.
                if Timestamp::now().as_millisecond().rem_euclid(60_000)>2_000 {
                    monitor.data.lock().unwrap().history.gap();
                    continue;
                }
                for incident in monitor.tick(&state,minute()) {
                    let m = monitor.clone();
                    workers.spawn(async move { m.explain(incident).await });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
