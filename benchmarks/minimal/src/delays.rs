//! The time each simulated delay took, by what it stands for, so that a stage's time splits into
//! its simulated delays and the rest.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

/// What a simulated delay stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum DelayKind {
    /// Submitting a log append.
    Append,
    /// Flushing an append, after the append returned.
    Flush,
    /// An AppendEntries request on the wire.
    NetworkRequest,
    /// An AppendEntries response on the wire.
    NetworkResponse,
    /// A log read for replication.
    ReplicationRead,
    /// A log read for apply.
    ApplyRead,
    /// The state-machine I/O of an `apply()` call, with the per-entry delay of that call, if set.
    ApplyIo,
    /// The per-entry delay of an `apply()` call that pays its I/O in the background.
    ApplyEntry,
}

impl fmt::Display for DelayKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Append => "append",
            Self::Flush => "flush",
            Self::NetworkRequest => "network_request",
            Self::NetworkResponse => "network_response",
            Self::ReplicationRead => "replication_read",
            Self::ApplyRead => "apply_read",
            Self::ApplyIo => "apply_io",
            Self::ApplyEntry => "apply_entry",
        };
        f.write_str(name)
    }
}

/// A delay of a streaming link: from the time the link takes an item from its input until it
/// yields it on the far side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LinkKind {
    Request,
    Response,
}

/// The time every simulated delay took, by kind.
///
/// A delay occupies a blocking-pool thread: [`Self::wait`] hands it to the thread, which sleeps,
/// and the calling task resumes after the thread returns. Each part is recorded apart:
/// `dispatch`, from the call until the thread runs, `sleep`, the sleep itself, and `resume`, from
/// the sleep's end until the caller runs again. Their sum is `actual`; `actual` less `requested`
/// is what the delay added to its stage beyond the time it simulates.
#[derive(Default)]
pub(crate) struct Delays {
    waits: Mutex<BTreeMap<DelayKind, WaitStats>>,
    links: Mutex<BTreeMap<LinkKind, LinkStats>>,
}

#[derive(Default)]
struct LinkStats {
    /// From taking each item from the input until yielding it.
    held: Histogram,
    /// The items that reached the far side after their deadline, and so waited for nothing.
    late: u64,
}

#[derive(Default)]
struct WaitStats {
    requested: Histogram,
    dispatch: Histogram,
    sleep: Histogram,
    resume: Histogram,
    actual: Histogram,
}

impl Delays {
    /// Occupy a blocking-pool thread for `delay`, like synchronous storage I/O, and record how
    /// long it took as a `kind` delay. A zero delay returns at once and is not recorded.
    ///
    /// Unlike `tokio::time::sleep()`, which rounds up to the 1 ms timer tick, this keeps
    /// sub-millisecond delays accurate.
    pub(crate) async fn wait(&self, kind: DelayKind, delay: Duration) -> Result<(), io::Error> {
        if delay.is_zero() {
            return Ok(());
        }
        let called = Instant::now();
        let sleep = tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            std::thread::sleep(delay);
            (started, Instant::now())
        });
        let (started, slept) = sleep.await.map_err(io::Error::other)?;
        let resumed = Instant::now();
        let mut waits = self.waits.lock().unwrap();
        let stats = waits.entry(kind).or_default();
        stats.requested.record(delay);
        stats.dispatch.record(started - called);
        stats.sleep.record(slept - started);
        stats.resume.record(resumed - slept);
        stats.actual.record(resumed - called);
        Ok(())
    }

    /// Record an item that a `kind` link took from its input at `taken` and yields now; `late`
    /// when it reached the far side after its deadline.
    pub(crate) fn record_link(&self, kind: LinkKind, taken: Instant, late: bool) {
        let mut links = self.links.lock().unwrap();
        let stats = links.entry(kind).or_default();
        stats.held.record(taken.elapsed());
        stats.late += u64::from(late);
    }

    /// Every kind with a recorded delay: its count and the mean, p50 and p99 of each part, in µs.
    pub(crate) fn report(&self) -> serde_json::Value {
        let waits = self.waits.lock().unwrap();
        let waits: serde_json::Map<_, _> = waits
            .iter()
            .map(|(kind, stats)| {
                let report = serde_json::json!({
                    "count": stats.actual.count,
                    "requested": stats.requested.report(),
                    "dispatch": stats.dispatch.report(),
                    "sleep": stats.sleep.report(),
                    "resume": stats.resume.report(),
                    "actual": stats.actual.report(),
                    "over_requested_mean_us": stats.actual.mean_us() - stats.requested.mean_us(),
                });
                (kind.to_string(), report)
            })
            .collect();
        let links = self.links.lock().unwrap();
        let links: serde_json::Map<_, _> = links
            .iter()
            .map(|(kind, stats)| {
                let name = match kind {
                    LinkKind::Request => "request",
                    LinkKind::Response => "response",
                };
                let report = serde_json::json!({"count": stats.held.count, "late": stats.late,
                    "taken_to_yielded": stats.held.report()});
                (name.to_string(), report)
            })
            .collect();
        serde_json::json!({"unit": "us", "waits": waits, "links": links,
            "scope": "every delay of the plain store and network since the router started; delays of \
                      realistic profiles are not recorded"})
    }

    /// One line per kind for the human-readable output: the requested and actual mean and the
    /// parts of the difference, in µs.
    pub(crate) fn summary(&self) -> String {
        let waits = self.waits.lock().unwrap();
        let mut lines = Vec::new();
        for (kind, stats) in waits.iter() {
            lines.push(format!(
                "{kind:<17} n {:>9}  requested {:>8.1}  actual {:>8.1} (p50 {:>8.1})  dispatch {:>6.1}  sleep over {:>6.1}  resume {:>6.1}",
                stats.actual.count,
                stats.requested.mean_us(),
                stats.actual.mean_us(),
                stats.actual.percentile_us(50),
                stats.dispatch.mean_us(),
                stats.sleep.mean_us() - stats.requested.mean_us(),
                stats.resume.mean_us(),
            ));
        }
        let links = self.links.lock().unwrap();
        for (kind, stats) in links.iter() {
            lines.push(format!(
                "link {kind:<12?} n {:>9}  late {:>9}  taken to yielded mean {:>8.1} (p50 {:>8.1})",
                stats.held.count,
                stats.late,
                stats.held.mean_us(),
                stats.held.percentile_us(50),
            ));
        }
        lines.join("\n")
    }
}

/// Nanosecond durations in buckets of at most 1/16 of their value: 16 buckets per power of two.
#[derive(Default)]
struct Histogram {
    buckets: Vec<u64>,
    count: u64,
    sum_ns: u128,
}

impl Histogram {
    fn record(&mut self, value: Duration) {
        let ns = u64::try_from(value.as_nanos()).unwrap_or(u64::MAX);
        let index = bucket(ns);
        if self.buckets.len() <= index {
            self.buckets.resize(index + 1, 0);
        }
        self.buckets[index] += 1;
        self.count += 1;
        self.sum_ns += u128::from(ns);
    }

    fn mean_us(&self) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        self.sum_ns as f64 / self.count as f64 / 1000.0
    }

    /// The upper bound, in µs, of the bucket that holds the `percent`-th percentile.
    fn percentile_us(&self, percent: u64) -> f64 {
        let rank = (self.count * percent).div_ceil(100).max(1);
        let mut seen = 0;
        for (index, count) in self.buckets.iter().enumerate() {
            seen += count;
            if seen >= rank {
                return upper_bound(index) as f64 / 1000.0;
            }
        }
        0.0
    }

    fn report(&self) -> serde_json::Value {
        serde_json::json!({"mean": self.mean_us(), "p50": self.percentile_us(50), "p99": self.percentile_us(99)})
    }
}

fn bucket(ns: u64) -> usize {
    let exponent = (u64::BITS - ns.leading_zeros()).saturating_sub(5);
    (exponent * 16) as usize + (ns >> exponent) as usize
}

fn upper_bound(index: usize) -> u64 {
    let exponent = (index / 16).saturating_sub(1) as u32;
    let mantissa = (index - exponent as usize * 16) as u64;
    ((mantissa + 1) << exponent) - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_bounds_its_values_within_a_sixteenth() {
        for ns in [0, 1, 31, 32, 33, 1_000, 123_456, 10_000_000] {
            let upper = upper_bound(bucket(ns));
            assert!(
                ns <= upper && upper <= ns + ns / 16 + 1,
                "{ns} in a bucket up to {upper}"
            );
        }
    }

    #[tokio::test]
    async fn a_delay_records_each_part_of_its_time() -> Result<(), io::Error> {
        let delays = Delays::default();
        delays.wait(DelayKind::Flush, Duration::from_millis(2)).await?;
        delays.wait(DelayKind::Flush, Duration::ZERO).await?;

        let report = delays.report();
        let flush = &report["waits"]["flush"];
        assert_eq!(1, flush["count"], "a zero delay is not recorded");
        let mean = |part: &str| flush[part]["mean"].as_f64().unwrap();
        assert!(mean("sleep") >= 2_000.0);
        assert!(mean("actual") >= mean("requested"));
        let parts = mean("dispatch") + mean("sleep") + mean("resume");
        assert!((parts - mean("actual")).abs() < 1.0, "the parts sum to the actual time");
        assert!(report["waits"].get("append").is_none());
        Ok(())
    }
}
