//! Timestamps of the steps of each write on one node, for splitting a write's latency into hops.
//!
//! Recording is off until [`enable()`] sets how many writes a node keeps. Every step is stamped with the host's monotonic clock,
//! `CLOCK_UPTIME_RAW` on macOS and `CLOCK_MONOTONIC` elsewhere, the clock that Python's
//! `time.monotonic_ns()` reads. Processes on one host can thus be compared step by step without
//! estimating clock offsets.

use std::sync::Mutex;
use std::sync::OnceLock;

use openraft::entry::RaftEntry;
use serde::Serialize;

/// How many writes a node's trace holds unless `--write-trace-capacity` says otherwise.
pub(crate) const DEFAULT_WRITES: u64 = 16_384;

/// The steps a node keeps per write of its capacity. A leader of three nodes records 14 per write,
/// fewer when appends and RPCs carry several.
const STEPS_PER_WRITE: u64 = 16;

static TRACE: OnceLock<Mutex<Trace>> = OnceLock::new();

struct Trace {
    steps: Vec<Step>,
    /// The most steps this node keeps; later steps are counted as dropped.
    capacity: usize,
    dropped: u64,
}

/// One step of the writes whose log indexes are `first..=last`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Step {
    step: &'static str,
    first: u64,
    last: u64,
    /// The node a replication step sends to.
    #[serde(skip_serializing_if = "Option::is_none")]
    peer: Option<String>,
    /// The Tokio task that recorded the step, when it ran in one.
    ///
    /// A replication task reads the log and sends the RPC that carries the entries it read, so the
    /// read of an RPC is the read with the RPC's task.
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<u64>,
    start_ns: u64,
    end_ns: u64,
}

/// Start recording steps in this process, keeping those of `writes` writes; a later call keeps the
/// first capacity.
pub(crate) fn enable(writes: u64) {
    TRACE.get_or_init(|| {
        Mutex::new(Trace {
            steps: Vec::new(),
            capacity: usize::try_from(writes.saturating_mul(STEPS_PER_WRITE)).unwrap_or(usize::MAX),
            dropped: 0,
        })
    });
}

pub(crate) fn enabled() -> bool {
    TRACE.get().is_some()
}

/// The current time on the host's monotonic clock, or `None` when recording is off.
pub(crate) fn now() -> Option<u64> {
    TRACE.get().map(|_| monotonic_ns())
}

/// The first and last log index of `entries`, or `None` when there are none: a request without
/// entries, such as a heartbeat, carries no write.
pub(crate) fn indexes<E>(entries: &[E]) -> Option<(u64, u64)>
where E: RaftEntry {
    match (entries.first(), entries.last()) {
        (Some(first), Some(last)) => Some((first.log_id().index(), last.log_id().index())),
        _ => None,
    }
}

/// Record a step that happened at one instant, `at`, on the host's monotonic clock.
///
/// The step happened before this call, so it has no task.
pub(crate) fn mark_at(step: &'static str, first: u64, last: u64, at: u64) {
    push(Step {
        step,
        first,
        last,
        peer: None,
        task: None,
        start_ns: at,
        end_ns: at,
    });
}

/// Record a step that happens at one instant, now.
pub(crate) fn mark(step: &'static str, first: u64, last: u64) {
    if let Some(now) = now() {
        push(Step {
            step,
            first,
            last,
            peer: None,
            task: current_task(),
            start_ns: now,
            end_ns: now,
        });
    }
}

/// Record a step that started at `start`, from [`now()`], and ends now.
pub(crate) fn span(step: &'static str, first: u64, last: u64, peer: Option<&str>, start: Option<u64>) {
    let Some(start_ns) = start else {
        return;
    };
    push(Step {
        step,
        first,
        last,
        peer: peer.map(str::to_string),
        task: current_task(),
        start_ns,
        end_ns: monotonic_ns(),
    });
}

/// The ID of the Tokio task that runs this call, or `None` outside a task, as on `raft-log`'s flush
/// thread.
fn current_task() -> Option<u64> {
    // `tokio::task::Id` shows its number but does not give it out.
    let id = tokio::task::try_id()?;
    Some(id.to_string().parse().expect("a Tokio task ID displays as a number"))
}

fn push(step: Step) {
    let Some(trace) = TRACE.get() else {
        return;
    };
    trace.lock().unwrap().push(step);
}

impl Trace {
    fn push(&mut self, step: Step) {
        if self.steps.len() < self.capacity {
            self.steps.push(step);
        } else {
            self.dropped += 1;
        }
    }
}

/// Return every recorded step, or `null` when recording is off.
pub(crate) fn report() -> serde_json::Value {
    let Some(trace) = TRACE.get() else {
        return serde_json::Value::Null;
    };
    let trace = trace.lock().unwrap();
    serde_json::json!({"clock": CLOCK_NAME, "steps": trace.steps, "dropped": trace.dropped})
}

#[cfg(target_os = "macos")]
const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
#[cfg(target_os = "macos")]
const CLOCK_NAME: &str = "CLOCK_UPTIME_RAW";

#[cfg(not(target_os = "macos"))]
const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
#[cfg(not(target_os = "macos"))]
const CLOCK_NAME: &str = "CLOCK_MONOTONIC";

/// The current time on the host's monotonic clock, in nanoseconds.
pub(crate) fn monotonic_ns() -> u64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `time` is a valid `timespec` for the call to write, and `CLOCK` is a clock that
    // every supported host provides.
    let result = unsafe { libc::clock_gettime(CLOCK, &mut time) };
    assert_eq!(0, result, "clock_gettime({CLOCK_NAME}) failed");
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_does_not_go_back() {
        let first = monotonic_ns();
        let second = monotonic_ns();
        assert!(first <= second);
    }

    #[test]
    fn steps_are_kept_once_enabled() {
        enable(DEFAULT_WRITES);
        let start = now();
        assert!(start.is_some());
        mark("append", 7, 8);
        span("replicate", 7, 8, Some("2"), start);

        let report = report();
        let steps = report["steps"].as_array().unwrap();
        let append = steps.iter().find(|step| step["step"] == "append" && step["first"] == 7).unwrap();
        assert_eq!(append["start_ns"], append["end_ns"]);
        assert!(append.get("peer").is_none());
        let replicate = steps.iter().find(|step| step["step"] == "replicate" && step["first"] == 7).unwrap();
        assert_eq!("2", replicate["peer"]);
        assert!(replicate["start_ns"].as_u64() <= replicate["end_ns"].as_u64());
        assert_eq!(CLOCK_NAME, report["clock"]);
    }

    #[test]
    fn a_step_can_be_recorded_at_a_given_time() {
        enable(DEFAULT_WRITES);
        mark_at("persisted", 9, 9, 1_234);

        let report = report();
        let steps = report["steps"].as_array().unwrap();
        let persisted = steps.iter().find(|step| step["step"] == "persisted" && step["first"] == 9).unwrap();
        assert_eq!(1_234, persisted["start_ns"]);
        assert_eq!(1_234, persisted["end_ns"]);
        assert!(persisted.get("task").is_none(), "a step recorded afterward has no task");
    }

    #[test]
    fn steps_beyond_the_capacity_are_counted_as_dropped() {
        let mut trace = Trace {
            steps: Vec::new(),
            capacity: 2,
            dropped: 0,
        };
        for index in 1..=5 {
            trace.push(Step {
                step: "append",
                first: index,
                last: index,
                peer: None,
                task: None,
                start_ns: 0,
                end_ns: 0,
            });
        }

        let kept: Vec<u64> = trace.steps.iter().map(|step| step.first).collect();
        assert_eq!(vec![1, 2], kept, "the first steps are kept");
        assert_eq!(3, trace.dropped);
    }

    #[tokio::test]
    async fn a_step_names_the_task_that_recorded_it() {
        enable(DEFAULT_WRITES);
        let recorder = tokio::spawn(async {
            mark("tasked", 11, 11);
            tokio::task::id().to_string()
        });
        let task = recorder.await.unwrap();

        let report = report();
        let steps = report["steps"].as_array().unwrap();
        let tasked = steps.iter().find(|step| step["step"] == "tasked").unwrap();
        assert_eq!(task, tasked["task"].to_string());
    }
}
