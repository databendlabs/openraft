//! The accounting of `process_profile.py`'s `Recorder`, kept per worker and merged at the end.

use std::collections::BTreeMap;
use std::collections::HashMap;

use serde::Serialize;

use crate::histogram::Histogram;

/// `process_profile.py` keeps the first eight oracle errors.
const KEPT_ORACLE_ERRORS: usize = 8;

/// The measured window of a run, in nanoseconds since the driver's origin.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Window {
    pub(crate) start: u64,
    pub(crate) end: u64,
    /// When the drain ends; no request is sent after it.
    pub(crate) deadline: u64,
}

impl Window {
    fn contains(&self, at: u64) -> bool {
        self.start <= at && at < self.end
    }
}

/// What one worker, or the generator, saw.
#[derive(Debug, Default, Serialize)]
pub(crate) struct Stats {
    /// Outcomes, and `offered`, `admitted` and `completed_in_window`, of the writes scheduled in
    /// the window.
    pub(crate) outcomes: BTreeMap<&'static str, u64>,
    /// Attempts over the whole run: `submitted`, `retry_attempts`, `availability_errors` and
    /// `uncertain_attempts`.
    pub(crate) attempts: BTreeMap<&'static str, u64>,
    pub(crate) latency: Histogram,
    pub(crate) client_delay: Histogram,
    pub(crate) service: Histogram,
    /// The kept attempts, as `history.jsonl` lines.
    #[serde(skip)]
    pub(crate) events: Vec<serde_json::Value>,
    /// The newest acknowledged `(version, value, operation)` of each key.
    #[serde(skip)]
    pub(crate) acknowledged: HashMap<String, (u64, String, u64)>,
    pub(crate) oracle_errors: Vec<String>,
    pub(crate) oracle_error_count: u64,
    pub(crate) last_success_ns: Option<u64>,
}

impl Stats {
    /// Account the outcome of a write scheduled at `scheduled`, first sent at `invoked` if it was
    /// sent, and finished at `finished`, as `Recorder.outcome()` does.
    pub(crate) fn outcome(
        &mut self,
        window: &Window,
        scheduled: u64,
        invoked: Option<u64>,
        finished: u64,
        outcome: &'static str,
    ) {
        if window.contains(scheduled) {
            *self.outcomes.entry(outcome).or_default() += 1;
            *self.outcomes.entry("offered").or_default() += 1;
            // Created at 0 too, as `process_profile.py` does.
            *self.outcomes.entry("admitted").or_default() += u64::from(!matches!(outcome, "rejected" | "missed"));
            if outcome == "completed" {
                self.latency.record(finished.saturating_sub(scheduled));
            }
            if let Some(invoked) = invoked {
                self.client_delay.record(invoked.saturating_sub(scheduled));
                self.service.record(finished.saturating_sub(invoked));
            }
        }
        if outcome == "completed" {
            self.last_success_ns = Some(self.last_success_ns.unwrap_or(0).max(finished));
            if window.contains(finished) {
                *self.outcomes.entry("completed_in_window").or_default() += 1;
            }
        }
    }

    pub(crate) fn attempt(&mut self, name: &'static str) {
        self.count_attempt(name, true);
    }

    /// Count an attempt under `name` if `counted`; the count exists at 0 too, as in
    /// `process_profile.py`.
    pub(crate) fn count_attempt(&mut self, name: &'static str, counted: bool) {
        *self.attempts.entry(name).or_default() += u64::from(counted);
    }

    pub(crate) fn acknowledge(&mut self, key: String, version: u64, value: String, operation: u64) {
        let newer = self.acknowledged.get(&key).is_none_or(|(known, _, _)| version > *known);
        if newer {
            self.acknowledged.insert(key, (version, value, operation));
        }
    }

    pub(crate) fn oracle_error(&mut self, error: String) {
        if self.oracle_errors.len() < KEPT_ORACLE_ERRORS {
            self.oracle_errors.push(error);
        }
        self.oracle_error_count += 1;
    }

    pub(crate) fn merge(&mut self, other: Self) {
        for (name, count) in other.outcomes {
            *self.outcomes.entry(name).or_default() += count;
        }
        for (name, count) in other.attempts {
            *self.attempts.entry(name).or_default() += count;
        }
        self.latency.merge(&other.latency);
        self.client_delay.merge(&other.client_delay);
        self.service.merge(&other.service);
        self.events.extend(other.events);
        for (key, (version, value, operation)) in other.acknowledged {
            self.acknowledge(key, version, value, operation);
        }
        for error in other.oracle_errors {
            if self.oracle_errors.len() < KEPT_ORACLE_ERRORS {
                self.oracle_errors.push(error);
            }
        }
        self.oracle_error_count += other.oracle_error_count;
        self.last_success_ns = self.last_success_ns.max(other.last_success_ns);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Window = Window {
        start: 100,
        end: 200,
        deadline: 300,
    };

    #[test]
    fn only_writes_scheduled_in_the_window_are_counted() {
        let mut stats = Stats::default();
        stats.outcome(&WINDOW, 150, Some(160), 190, "completed");
        stats.outcome(&WINDOW, 90, Some(95), 150, "completed");
        stats.outcome(&WINDOW, 160, None, 160, "rejected");

        let want = BTreeMap::from([
            ("admitted", 1),
            ("completed", 1),
            ("completed_in_window", 2),
            ("offered", 2),
            ("rejected", 1),
        ]);
        assert_eq!(
            want, stats.outcomes,
            "the warmup write completes in the window but is not offered"
        );
        assert_eq!(1, stats.latency.count_for_test());
        assert_eq!(Some(190), stats.last_success_ns);
    }

    #[test]
    fn merging_keeps_each_key_s_newest_acknowledgement() {
        let mut first = Stats::default();
        first.acknowledge("k".into(), 2, "b".into(), 7);
        let mut second = Stats::default();
        second.acknowledge("k".into(), 1, "a".into(), 3);
        second.acknowledge("j".into(), 1, "c".into(), 4);
        second.oracle_error("wrong value".into());
        first.merge(second);

        assert_eq!(Some(&(2, "b".to_string(), 7)), first.acknowledged.get("k"));
        assert_eq!(2, first.acknowledged.len());
        assert_eq!(1, first.oracle_error_count);
    }
}
