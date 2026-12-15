//! Budgets belong to named resources. Only an administrator can bind caller keys.
use crate::{Error, Result};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetScope {
    Device,
    User,
    Agent,
    Team,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetSpec {
    pub scope: BudgetScope,
    pub caller_key_ids: Vec<String>,
    pub daily_micros: Option<u64>,
    pub weekly_micros: Option<u64>,
    pub monthly_micros: Option<u64>,
}

impl BudgetSpec {
    pub fn validate(&self) -> Result<()> {
        let mut ids = HashSet::new();
        if self.caller_key_ids.is_empty()
            || self
                .caller_key_ids
                .iter()
                .any(|id| id.trim().is_empty() || !ids.insert(id))
        {
            return Err(Error::Invalid(
                "choose one or more distinct caller key IDs".into(),
            ));
        }
        let caps = [self.daily_micros, self.weekly_micros, self.monthly_micros];
        if caps.iter().all(Option::is_none)
            || caps
                .into_iter()
                .flatten()
                .any(|n| n > i64::MAX as u64 / 1000)
        {
            return Err(Error::Invalid(
                "set at least one USD micro limit, each at most 9223372036854775".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct Budget {
    pub name: String,
    pub spec: std::sync::Arc<BudgetSpec>,
}

/// UTC epoch days. A reservation always settles against its original day.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Windows {
    pub daily: i64,
    pub weekly: i64,
    pub monthly: i64,
}

impl Windows {
    pub fn now() -> Self {
        Self::at(Timestamp::now())
    }
    pub fn at(time: Timestamp) -> Self {
        let daily = time.as_second().div_euclid(86400);
        let date = time.to_zoned_datetime(jiff::tz::TimeZone::UTC).date();
        Self {
            daily,
            weekly: daily - (daily + 3).rem_euclid(7),
            monthly: daily - i64::from(date.day()) + 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_roll_independently_at_utc_midnight() {
        let at = |s: &str| Windows::at(s.parse().unwrap());
        let sun = at("2024-03-31T23:59:59Z");
        let mon = at("2024-04-01T00:00:00Z");
        assert_eq!(sun.daily + 1, mon.daily);
        assert_eq!(sun.weekly + 7, mon.weekly);
        assert_eq!(sun.monthly + 31, mon.monthly);
        let wed = at("2025-01-01T00:00:00Z");
        assert_eq!(wed.weekly, at("2024-12-30T00:00:00Z").daily);
        assert_eq!(wed.daily, wed.monthly);
        assert_eq!(
            at("2024-02-29T23:59:59Z").monthly,
            at("2024-02-01T00:00:00Z").daily
        );
    }
}
