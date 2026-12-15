//! A fixed-size distribution and counter differences. No request bodies or labels.
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use kalgateway_usage::UsageTotals;
use serde::{Deserialize, Serialize};

use super::{utc, SharedState};

const BOUNDS_US: [u64; 28] = [
    100,
    250,
    500,
    1_000,
    2_000,
    5_000,
    10_000,
    20_000,
    50_000,
    100_000,
    200_000,
    350_000,
    500_000,
    750_000,
    1_000_000,
    1_500_000,
    2_000_000,
    3_000_000,
    5_000_000,
    10_000_000,
    20_000_000,
    30_000_000,
    60_000_000,
    120_000_000,
    300_000_000,
    600_000_000,
    1_800_000_000,
    3_600_000_000,
];
const BINS: usize = BOUNDS_US.len() + 1;

#[derive(Default)]
pub(super) struct Traffic {
    // One increment per response keeps status counts consistent with the histogram.
    histogram: [[AtomicU64; BINS]; 3],
}

impl Traffic {
    pub fn observe(&self, status: u16, micros: u64) {
        let bin = BOUNDS_US.partition_point(|&limit| limit < micros);
        let class = match status {
            500.. => 2,
            400.. => 1,
            _ => 0,
        };
        self.histogram[class][bin].fetch_add(1, Relaxed);
    }

    pub fn snapshot(&self, state: &SharedState, totals: &UsageTotals) -> Counts {
        let metrics = &state.metrics;
        let (upstream_busy, upstream_throttled) = state.upstreams.pressure();
        let bins = self
            .histogram
            .each_ref()
            .map(|group| group.each_ref().map(|bin| bin.load(Relaxed)));
        Counts {
            histogram: std::array::from_fn(|i| bins.iter().map(|group| group[i]).sum()),
            client_errors: bins[1].iter().sum(),
            server_errors: bins[2].iter().sum(),
            failovers: metrics.failovers.get(),
            rate_limited: metrics.rate_limited.get(),
            overloaded: metrics.overloaded.get(),
            upstream_busy,
            upstream_throttled,
            hits: metrics.cache_hits.get(),
            misses: metrics.cache_misses.get(),
            tokens: totals.tokens.load(Relaxed),
            reported: totals.reported.load(Relaxed),
            cost_micros: totals.cost_micros.load(Relaxed),
            priced: totals.priced.load(Relaxed),
            dropped: state.usage.as_ref().map_or(0, |u| u.dropped()),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Counts {
    histogram: [u64; BINS],
    client_errors: u64,
    server_errors: u64,
    failovers: u64,
    rate_limited: u64,
    overloaded: u64,
    upstream_busy: u64,
    upstream_throttled: u64,
    hits: u64,
    misses: u64,
    tokens: u64,
    reported: u64,
    cost_micros: u64,
    priced: u64,
    dropped: u64,
}

impl Counts {
    fn combine(mut self, rhs: Self, op: fn(u64, u64) -> Option<u64>) -> Option<Self> {
        for (left, right) in self.histogram.iter_mut().zip(rhs.histogram) {
            *left = op(*left, right)?;
        }
        macro_rules! combine_fields {
            ($($field:ident),+) => { $(self.$field = op(self.$field, rhs.$field)?;)+ };
        }
        combine_fields!(
            client_errors,
            server_errors,
            failovers,
            rate_limited,
            overloaded,
            upstream_busy,
            upstream_throttled,
            hits,
            misses,
            tokens,
            reported,
            cost_micros,
            priced,
            dropped
        );
        Some(self)
    }

    fn percentile(&self, rank: u64) -> Option<f64> {
        let mut n = 0;
        for (&count, bound) in self.histogram.iter().zip(BOUNDS_US) {
            n += count;
            if rank > 0 && n >= rank {
                return Some(bound as f64 / 1000.0);
            }
        }
        // Do not claim an upper bound when the percentile is in the overflow bin.
        None
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    RequestsPerSecond,
    ClientErrorPct,
    ServerErrorPct,
    P95Ms,
    Failovers,
    RateLimited,
    Overloaded,
    UpstreamBusy,
    UpstreamThrottled,
    CacheHitPct,
    Tokens,
    CostMicros,
    Dropped,
    MissingMinutes,
    RecordingOff,
}

#[derive(Serialize)]
pub(super) struct Window {
    pub start: String,
    pub end: String,
    pub minutes: u64,
    pub complete: bool,
    pub low_volume: bool,
    pub requests: u64,
    pub client_errors: u64,
    pub server_errors: u64,
    pub cache_lookups: u64,
    pub cache_hits: u64,
    pub priced_calls: u64,
    pub calls_reporting_tokens: u64,
    pub p50_ms: Option<f64>,
    pub p99_ms: Option<f64>,
    pub over_one_hour: u64,
    pub values: BTreeMap<Signal, Option<f64>>,
}

#[derive(Serialize)]
pub(super) struct Comparison {
    pub window_minutes: u64,
    pub current: Window,
    pub previous: Window,
    pub delta: BTreeMap<Signal, Option<f64>>,
    pub requests_per_minute: Vec<Option<u64>>,
}

#[derive(Default)]
pub(super) struct History {
    baseline: Option<(i64, Counts)>,
    buckets: VecDeque<(i64, Counts)>,
    pub first: Option<i64>,
}

impl History {
    // Index by exclusive end minute. Never fold a multi-minute gap into a single bucket.
    pub fn sample(&mut self, end: i64, counts: Counts) {
        let last = self.baseline.replace((end, counts));
        self.first.get_or_insert(end);
        if let Some((previous, old)) = last {
            if end <= previous {
                self.buckets.clear();
                self.first = Some(end);
            } else if end == previous + 1 {
                if let Some(delta) = counts.combine(old, u64::checked_sub) {
                    self.buckets.push_back((end, delta));
                }
            }
        }
        self.buckets.retain(|(at, _)| *at > end - 120);
    }

    pub fn gap(&mut self) {
        self.baseline = None;
    }

    pub fn latest(&self) -> Option<String> {
        self.buckets.back().map(|(end, _)| utc(*end))
    }

    pub fn compare(&self, end: i64, width: u64, minimum: u64, recording: bool) -> Comparison {
        let current = self.window(end, width, minimum, recording);
        let previous = self.window(end - width as i64, width, minimum, recording);
        let delta = current
            .values
            .iter()
            .map(|(&signal, &value)| {
                let diff =
                    if current.complete && previous.complete && signal != Signal::RecordingOff {
                        value
                            .zip(previous.values[&signal])
                            .map(|(now, before)| now - before)
                    } else {
                        None
                    };
                (signal, diff)
            })
            .collect();
        let mut requests_per_minute = vec![None; width as usize];
        for &(at, counts) in &self.buckets {
            if at > end - width as i64 && at <= end {
                requests_per_minute[(at - end + width as i64 - 1) as usize] =
                    Some(counts.histogram.iter().sum());
            }
        }
        Comparison {
            requests_per_minute,
            window_minutes: width,
            current,
            previous,
            delta,
        }
    }

    fn window(&self, end: i64, width: u64, minimum: u64, recording: bool) -> Window {
        use Signal::*;
        let start = end - width as i64;
        let mut c = Counts::default();
        let mut minutes = 0;
        for &(at, part) in &self.buckets {
            if at > start && at <= end {
                c = c.combine(part, |a, b| Some(a.saturating_add(b))).unwrap();
                minutes += 1;
            }
        }
        let n = c.histogram.iter().sum::<u64>();
        let searches = c.hits + c.misses;
        let ratio = |x: u64, y: u64| (y > 0).then(|| 100.0 * x as f64 / y as f64);
        let count = |x: u64| (minutes > 0).then_some(x as f64);
        let values = BTreeMap::from([
            (
                RequestsPerSecond,
                (minutes > 0).then(|| n as f64 / (minutes * 60) as f64),
            ),
            (ClientErrorPct, ratio(c.client_errors, n)),
            (ServerErrorPct, ratio(c.server_errors, n)),
            (P95Ms, c.percentile((95 * n).div_ceil(100))),
            (Failovers, count(c.failovers)),
            (RateLimited, count(c.rate_limited)),
            (Overloaded, count(c.overloaded)),
            (UpstreamBusy, count(c.upstream_busy)),
            (UpstreamThrottled, count(c.upstream_throttled)),
            (CacheHitPct, ratio(c.hits, searches)),
            (Tokens, (c.reported > 0).then_some(c.tokens as f64)),
            (CostMicros, (c.priced > 0).then_some(c.cost_micros as f64)),
            (Dropped, count(c.dropped)),
            (MissingMinutes, Some((width - minutes) as f64)),
            (RecordingOff, Some(u8::from(!recording) as f64)),
        ]);
        Window {
            start: utc(start),
            end: utc(end),
            minutes,
            complete: minutes == width,
            low_volume: n < minimum,
            requests: n,
            client_errors: c.client_errors,
            server_errors: c.server_errors,
            cache_lookups: searches,
            cache_hits: c.hits,
            priced_calls: c.priced,
            calls_reporting_tokens: c.reported,
            p50_ms: c.percentile(n.div_ceil(2)),
            p99_ms: c.percentile((99 * n).div_ceil(100)),
            over_one_hour: c.histogram[BINS - 1],
            values,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Signal::*;

    #[test]
    fn startup_quiet_minutes_gaps_resets_and_retention() {
        let mut h = History::default();
        h.sample(0, Counts::default());
        let empty = h.compare(0, 5, 10, true);
        assert_eq!(empty.current.minutes, 0);
        assert_eq!(empty.current.values[&RequestsPerSecond], None);
        for end in 1..=125 {
            h.sample(end, Counts::default());
        }
        assert_eq!(h.buckets.len(), 120);
        let quiet = h.compare(125, 60, 10, true);
        assert!(quiet.current.complete && quiet.previous.complete);
        assert_eq!(quiet.current.values[&RequestsPerSecond], Some(0.));
        assert_eq!(quiet.current.values[&ServerErrorPct], None);
        assert_eq!(quiet.current.values[&CostMicros], None);
        assert_eq!(quiet.current.values[&CacheHitPct], None);
        h.sample(
            127,
            Counts {
                hits: 15,
                ..Counts::default()
            },
        );
        h.sample(128, Counts::default());
        let gap = h.compare(128, 5, 10, true);
        assert_eq!(gap.current.minutes, 2);
        assert_eq!(gap.current.values[&MissingMinutes], Some(3.));
        assert_eq!(
            gap.requests_per_minute,
            vec![Some(0), Some(0), None, None, None]
        );
        assert!(gap.delta.values().all(Option::is_none));
        h.sample(119, Counts::default());
        assert!(h.buckets.is_empty());
    }

    #[test]
    fn merged_histogram_ratios_and_adjacent_windows() {
        let mut h = History::default();
        let mut c = Counts::default();
        h.sample(0, c);
        for end in 1..=10 {
            c.histogram[2] += 100;
            if end > 5 {
                c.server_errors += 6;
                c.upstream_busy += 3;
                c.upstream_throttled += 2;
            }
            if end == 6 {
                c.hits = 90;
                c.misses = 10;
            }
            if end == 7 {
                c.misses += 100;
            }
            if end == 8 {
                c.histogram[2] -= 30;
                c.histogram[10] += 30;
            }
            h.sample(end, c);
        }
        let pair = h.compare(10, 5, 20, true);
        assert_eq!(pair.current.requests, 500);
        assert_eq!(pair.current.values[&UpstreamBusy], Some(15.));
        assert_eq!(pair.delta[&UpstreamThrottled], Some(10.));
        assert_eq!(pair.previous.requests, 500);
        assert_eq!(pair.current.p50_ms, Some(0.5));
        assert_eq!(pair.current.values[&P95Ms], Some(200.));
        assert_eq!(pair.current.values[&CacheHitPct], Some(45.));
        assert_eq!(pair.delta[&ServerErrorPct], Some(6.));
        assert_eq!(pair.current.start, pair.previous.end);
        assert_eq!(pair.delta[&CacheHitPct], None);
        assert!(!h.compare(10, 15, 20, true).current.low_volume);
    }

    #[test]
    fn repeated_breaches_merge_and_data_loss_never_resolves_alerts() {
        use super::super::watch::{Watch, WatchConfig};
        let config = WatchConfig::default();
        let mut watch = Watch::default();
        let mut h = History::default();
        let mut c = Counts::default();
        h.sample(0, c);
        for end in 1..=7 {
            c.histogram[1] += 100;
            c.server_errors += 10;
            h.sample(end, c);
            let opened = watch.evaluate(&config, &h.compare(end, 5, 20, true), end, end >= 5, 7);
            assert_eq!(opened.len(), usize::from(end == 6));
        }
        let id = watch.incidents[0].id.clone();
        assert_eq!(watch.incidents.len(), 1);
        assert!(watch.action(&id, "acknowledge") && watch.action(&id, "mute"));
        assert!(!watch.action(&id, "delete"));
        assert!(watch.incidents[0].muted && watch.incidents[0].acknowledged);
        for end in 9..=16 {
            c.histogram[1] += 100;
            h.sample(end, c);
            watch.evaluate(&config, &h.compare(end, 5, 20, true), end, true, 7);
            if end <= 14 {
                assert!(watch
                    .incidents
                    .iter()
                    .find(|i| i.id == id)
                    .unwrap()
                    .recovered
                    .is_none())
            }
        }
        assert_eq!(watch.incidents.len(), 2);
        assert!(watch.incidents.iter().all(|i| i.recovered.is_some()));
        assert!(!watch.action(&id, "mute"));
    }
}
