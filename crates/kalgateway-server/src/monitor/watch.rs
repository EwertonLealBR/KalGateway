use std::collections::VecDeque;

use anyhow::ensure;
use serde::{Deserialize, Serialize};

use super::advice::AdviceConfig;
use super::trends::{Comparison, Signal};
use super::utc;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WatchConfig {
    pub enabled: bool,
    pub window_minutes: u64,
    pub min_requests: u64,
    pub breaches: u16,
    pub recoveries: u16,
    pub rules: Vec<Rule>,
    pub explanation: Option<AdviceConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub signal: Signal,
    pub threshold: f64,
    #[serde(default)]
    pub change: bool,
    #[serde(default)]
    pub below: bool,
}

impl Default for WatchConfig {
    fn default() -> Self {
        use Signal::*;
        Self {
            enabled: false,
            window_minutes: 5,
            min_requests: 20,
            breaches: 2,
            recoveries: 2,
            rules: [
                (ServerErrorPct, 5.0),
                (ClientErrorPct, 25.0),
                (P95Ms, 3000.0),
                (Failovers, 5.0),
                (RateLimited, 10.0),
                (Overloaded, 0.0),
                (UpstreamBusy, 0.0),
                (UpstreamThrottled, 0.0),
                (Dropped, 0.0),
                (MissingMinutes, 0.0),
                (RecordingOff, 0.0),
            ]
            .into_iter()
            .map(|(signal, threshold)| Rule {
                signal,
                threshold,
                change: false,
                below: false,
            })
            .chain([Rule {
                signal: CacheHitPct,
                threshold: -20.0,
                change: true,
                below: true,
            }])
            .collect(),
            explanation: None,
        }
    }
}

impl WatchConfig {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            matches!(self.window_minutes, 5 | 15 | 60),
            "watch.window_minutes must be 5, 15 or 60"
        );
        ensure!(
            self.min_requests > 0 && self.breaches > 0 && self.recoveries > 0,
            "Watch requires positive sample and persistence thresholds"
        );
        ensure!(
            !self.rules.is_empty() && self.rules.len() <= 24,
            "Watch needs 1 to 24 rules"
        );
        for (i, rule) in self.rules.iter().enumerate() {
            ensure!(rule.threshold.is_finite(), "Watch threshold must be finite");
            ensure!(
                !self.rules[..i].iter().any(|r| r.signal == rule.signal),
                "duplicate Watch signal"
            );
            ensure!(
                !rule.change
                    || !matches!(rule.signal, Signal::MissingMinutes | Signal::RecordingOff),
                "data availability rules require absolute thresholds"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Serialize)]
pub(super) struct Incident {
    pub id: String,
    pub rule: Rule,
    pub opened: String,
    pub updated: String,
    pub recovered: Option<String>,
    pub acknowledged: bool,
    pub muted: bool,
    pub previous: Option<f64>,
    pub current: f64,
    pub latest_observed: f64,
    pub observed: f64,
    pub requests: u64,
    pub revision: u64,
    pub advice: Option<String>,
    pub advice_status: &'static str,
}

#[derive(Default)]
struct Streak {
    bad: u16,
    good: u16,
}

#[derive(Default)]
pub(super) struct Watch {
    streaks: Vec<Streak>,
    pub incidents: VecDeque<Incident>,
}

impl Watch {
    pub fn evaluate(
        &mut self,
        config: &WatchConfig,
        pair: &Comparison,
        end: i64,
        warmed: bool,
        revision: u64,
    ) -> Vec<Incident> {
        let mut opened = vec![];
        self.streaks
            .resize_with(config.rules.len(), Default::default);
        for (rule, streak) in config.rules.iter().zip(&mut self.streaks) {
            let signal = rule.signal;
            let sufficient = |w: &super::trends::Window| match signal {
                Signal::RecordingOff => true,
                Signal::MissingMinutes => warmed,
                Signal::Dropped
                | Signal::Overloaded
                | Signal::UpstreamBusy
                | Signal::UpstreamThrottled
                | Signal::RateLimited
                | Signal::Failovers => w.complete,
                Signal::CacheHitPct => w.complete && w.cache_lookups >= config.min_requests,
                Signal::RequestsPerSecond => w.complete,
                Signal::Tokens => w.complete && w.calls_reporting_tokens >= config.min_requests,
                Signal::CostMicros => w.complete && w.priced_calls >= config.min_requests,
                _ => w.complete && !w.low_volume,
            };
            let previous = pair.previous.values[&signal]
                .filter(|_| pair.previous.complete && signal != Signal::RecordingOff);
            let current = pair.current.values[&signal];
            let observed = if rule.change {
                pair.delta[&signal]
            } else {
                current
            };
            let Some((current, observed)) = current.zip(observed).filter(|_| {
                sufficient(&pair.current) && (!rule.change || sufficient(&pair.previous))
            }) else {
                // Unknown evidence neither opens nor resolves an incident.
                *streak = Streak::default();
                continue;
            };
            let bad = if rule.below {
                observed < rule.threshold
            } else {
                observed > rule.threshold
            };
            streak.bad = if bad { streak.bad.saturating_add(1) } else { 0 };
            streak.good = if bad {
                0
            } else {
                streak.good.saturating_add(1)
            };
            let active = self
                .incidents
                .iter_mut()
                .find(|i| i.rule.signal == signal && i.recovered.is_none());
            if let Some(i) = active {
                i.updated = utc(end);
                i.latest_observed = observed;
                if streak.good >= config.recoveries {
                    i.recovered = Some(utc(end));
                    tracing::info!(?signal, incident = %i.id, "Watch recovered");
                }
            } else if streak.bad >= config.breaches {
                let incident = Incident {
                    id: kalgateway_core::new_id(),
                    rule: rule.clone(),
                    opened: utc(end),
                    updated: utc(end),
                    recovered: None,
                    acknowledged: false,
                    muted: false,
                    previous,
                    current,
                    observed,
                    latest_observed: observed,
                    requests: pair.current.requests,
                    revision,
                    advice: None,
                    advice_status: "off",
                };
                tracing::warn!(
                    ?signal,
                    incident = %incident.id,
                    observed,
                    revision,
                    "Watch threshold breached"
                );
                opened.push(incident.clone());
                self.incidents.push_front(incident);
                if self.incidents.len() > 32 {
                    if let Some(pos) = self.incidents.iter().rposition(|i| i.recovered.is_some()) {
                        self.incidents.remove(pos);
                    }
                }
            }
        }
        opened
    }

    pub fn action(&mut self, id: &str, action: &str) -> bool {
        let Some(i) = self
            .incidents
            .iter_mut()
            .find(|i| i.id == id && i.recovered.is_none())
        else {
            return false;
        };
        match action {
            "acknowledge" => i.acknowledged = true,
            "mute" => i.muted = true,
            "unmute" => i.muted = false,
            _ => return false,
        }
        true
    }
}
