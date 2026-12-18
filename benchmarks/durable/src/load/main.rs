//! `bench-durable-load`: the load generator that `process_profile.py --load-generator rust` runs
//! for the workload phase of a run.
//!
//! It sends the writes and reads that the Python driver would send, scheduled from the driver's
//! origin on the host's monotonic clock, and writes to `--output` one JSON object with what the
//! driver's `Recorder` would hold: per kind of operation the outcome and attempt counts, the
//! latency histograms bucket for bucket, the queue's peak and the oracle errors; and the kept
//! history events and the newest acknowledged value of each key; and its own CPU time over the
//! measured window and its Tokio worker count. The driver reads it back into its `Recorder` and
//! reports the run as usual. The driver injects a fault scenario's fault itself while this runs.

mod acknowledged;
#[path = "../clock.rs"]
mod clock;
mod cpu;
mod dispatch;
mod histogram;
mod kind;
mod leader;
mod plan;
mod stats;
mod workload;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use serde_json::json;

use crate::acknowledged::Acknowledged;
use crate::leader::Leader;
use crate::plan::Plan;
use crate::stats::Window;
use crate::workload::Load;
use crate::workload::Outcome;
use crate::workload::Produced;
use crate::workload::Workload;

#[derive(Parser, Debug)]
struct Options {
    /// A node as `ID=host:port`, its API address; once per node. A failed write asks the nodes in
    /// this order for the leader.
    #[arg(long = "node", value_parser = node, required = true)]
    nodes: Vec<(u64, String)>,
    /// The node the writes, and reads without `--read-on-follower`, go to first.
    #[arg(long)]
    leader_id: u64,
    /// The driver's origin on the host's monotonic clock, in nanoseconds; arrivals and every
    /// recorded time count from it.
    #[arg(long)]
    origin_ns: u64,
    #[arg(long)]
    write_rate: f64,
    /// The tasks that send writes.
    #[arg(long)]
    clients: usize,
    #[arg(long, default_value_t = 0.0)]
    read_rate: f64,
    /// The tasks that send reads.
    #[arg(long, default_value_t = 0)]
    read_clients: usize,
    /// Read from this node's `/follower_read` instead of the leader's `/linearizable_read`.
    #[arg(long)]
    read_on_follower: Option<u64>,
    #[arg(long)]
    warmup: f64,
    #[arg(long)]
    seconds: f64,
    #[arg(long)]
    drain: f64,
    #[arg(long)]
    request_timeout: f64,
    /// The operations each kind's queue holds.
    #[arg(long)]
    queue_capacity: usize,
    #[arg(long)]
    keys: u64,
    #[arg(long)]
    payload_bytes: usize,
    #[arg(long)]
    hot_key_percent: u64,
    #[arg(long)]
    seed: u64,
    #[arg(long)]
    run_id: String,
    /// Keep the history of one operation in this many; 0 keeps none.
    #[arg(long)]
    history_every: u64,
    /// The most history events kept; the oldest are dropped first.
    #[arg(long)]
    history_capacity: usize,
    /// Tokio worker threads; the CPUs the process may run on by default.
    #[arg(long)]
    threads: Option<usize>,
    #[arg(long)]
    output: PathBuf,
}

fn node(item: &str) -> Result<(u64, String), String> {
    let (id, address) = item.split_once('=').ok_or_else(|| format!("expect ID=host:port, got {item:?}"))?;
    let id = id.parse().map_err(|e| format!("node ID {id:?}: {e}"))?;
    Ok((id, address.to_string()))
}

fn nanoseconds(seconds: f64) -> u64 {
    (seconds * 1e9) as u64
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn workload(options: &Options) -> io::Result<Workload> {
    for (rate, clients) in [
        (options.write_rate, options.clients),
        (options.read_rate, options.read_clients),
    ] {
        if !(rate.is_finite() && rate >= 0.0) || (rate > 0.0 && clients == 0) {
            return Err(invalid(
                "a rate must be finite and nonnegative, and a positive one needs clients",
            ));
        }
    }
    if options.write_rate + options.read_rate == 0.0 || options.queue_capacity == 0 || options.keys == 0 {
        return Err(invalid("a rate, the queue capacity and the keys must be positive"));
    }
    let read_on_follower = match options.read_on_follower {
        None => None,
        Some(id) => {
            let found = options.nodes.iter().find(|(node, _)| *node == id);
            let (_, address) = found.ok_or_else(|| invalid(format!("read-on-follower {id} is not a node")))?;
            Some((id, address.clone()))
        }
    };
    let leader = Leader::new(options.nodes.clone(), options.leader_id).map_err(invalid)?;
    let start = nanoseconds(options.warmup);
    let end = start + nanoseconds(options.seconds);
    Ok(Workload {
        plan: Plan {
            run_id: options.run_id.clone(),
            seed: options.seed,
            keys: options.keys,
            hot_key_percent: options.hot_key_percent,
            payload_bytes: options.payload_bytes,
            history_every: options.history_every,
        },
        window: Window {
            start,
            end,
            deadline: end + nanoseconds(options.drain),
        },
        origin_ns: options.origin_ns,
        writes: Load {
            rate: options.write_rate,
            clients: options.clients,
        },
        reads: Load {
            rate: options.read_rate,
            clients: options.read_clients,
        },
        read_on_follower,
        queue_capacity: options.queue_capacity,
        request_timeout_ns: nanoseconds(options.request_timeout),
        leader,
        acknowledged: Acknowledged::new(options.keys),
    })
}

/// The JSON object that `process_profile.py` reads back: per kind its stats and queue peak, the
/// `capacity` newest events of both kinds, each acknowledged key's `[version, value, operation]`,
/// and `leader`, the node the writes went to last.
fn report(outcome: Outcome, workload: &Workload, capacity: usize) -> serde_json::Value {
    let Outcome {
        writes: Produced {
            stats: mut writes,
            peak_queue: write_peak,
        },
        reads: Produced {
            stats: mut reads,
            peak_queue: read_peak,
        },
        started_ns,
        generator_late,
    } = outcome;
    let mut events = std::mem::take(&mut writes.events);
    events.append(&mut reads.events);
    events.sort_by_key(|event| event["attempt_invoked_ns"].as_u64());
    let dropped = events.len().saturating_sub(capacity);
    events.drain(..dropped);
    let plan = &workload.plan;
    let acknowledged = workload.acknowledged.entries().map(|(index, ack)| {
        let value = plan.value(ack.operation);
        (plan.key(index), json!([ack.version, value, ack.operation]))
    });
    let acknowledged: serde_json::Map<String, serde_json::Value> = acknowledged.collect();
    json!({"clock": clock::CLOCK_NAME, "stats": {"write": writes, "read": reads},
        "peak_queue": {"write": write_peak, "read": read_peak}, "started_ns": started_ns,
        "generator_late": generator_late, "events": events, "events_dropped": dropped, "acknowledged": acknowledged,
        "leader": workload.leader.current().0})
}

fn main() -> io::Result<()> {
    let options = Options::parse();
    let workload = Arc::new(workload(&options)?);
    let cpu = cpu::measure_window(options.origin_ns, workload.window);
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    if let Some(threads) = options.threads {
        builder.worker_threads(threads);
    }
    let runtime = builder.enable_all().build()?;
    let outcome = runtime.block_on(workload.clone().run())?;
    let mut report = report(outcome, &workload, options.history_capacity);
    report["threads"] = json!(runtime.metrics().num_workers());
    // The window ends before the drain, so the reading is done by now.
    report["cpu"] = json!(cpu.join().map_err(|_| io::Error::other("the CPU reading panicked"))??);
    std::fs::write(&options.output, serde_json::to_vec(&report).map_err(io::Error::other)?)
}

#[cfg(test)]
mod main_test;
