//! `bench-durable-load`: the load generator that `process_profile.py --load-generator rust` runs
//! for the workload phase of a writes-only run.
//!
//! It sends the writes that the Python driver would send, scheduled from the driver's origin on
//! the host's monotonic clock, and writes to `--output` one JSON object with what the driver's
//! `Recorder` would hold: the outcome and attempt counts, the latency histograms bucket for bucket,
//! the queue's peak, the kept history events, the newest acknowledged value of each key and the
//! oracle errors. The driver reads it back into its `Recorder` and reports the run as usual.

#[path = "../clock.rs"]
mod clock;
mod histogram;
mod plan;
mod stats;
mod workload;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use serde_json::json;

use crate::plan::Plan;
use crate::stats::Window;
use crate::workload::Outcome;
use crate::workload::Workload;

#[derive(Parser, Debug)]
struct Options {
    /// The leader's API address, `host:port`.
    #[arg(long)]
    leader: String,
    /// The leader's node ID, which each history event names as its target.
    #[arg(long)]
    leader_id: u64,
    /// The driver's origin on the host's monotonic clock, in nanoseconds; arrivals and every
    /// recorded time count from it.
    #[arg(long)]
    origin_ns: u64,
    #[arg(long)]
    write_rate: f64,
    #[arg(long)]
    clients: usize,
    #[arg(long)]
    warmup: f64,
    #[arg(long)]
    seconds: f64,
    #[arg(long)]
    drain: f64,
    #[arg(long)]
    request_timeout: f64,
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
    /// Keep the history of one write in this many; 0 keeps none.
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

fn nanoseconds(seconds: f64) -> u64 {
    (seconds * 1e9) as u64
}

fn workload(options: &Options) -> io::Result<Workload> {
    if options.write_rate.is_nan()
        || options.write_rate <= 0.0
        || options.clients == 0
        || options.queue_capacity == 0
        || options.keys == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the rate, the clients, the queue capacity and the keys must be positive",
        ));
    }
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
        rate: options.write_rate,
        clients: options.clients,
        queue_capacity: options.queue_capacity,
        request_timeout_ns: nanoseconds(options.request_timeout),
        url: format!("http://{}/write", options.leader),
        target: options.leader_id,
    })
}

/// The JSON object that `process_profile.py` reads back: `capacity` events at most, the newest.
fn report(outcome: Outcome, capacity: usize) -> serde_json::Value {
    let Outcome {
        mut stats,
        peak_queue,
        started_ns,
        generator_late,
    } = outcome;
    let mut events = std::mem::take(&mut stats.events);
    events.sort_by_key(|event| event["attempt_invoked_ns"].as_u64());
    let dropped = events.len().saturating_sub(capacity);
    events.drain(..dropped);
    let acknowledged: serde_json::Map<String, serde_json::Value> = std::mem::take(&mut stats.acknowledged)
        .into_iter()
        .map(|(key, (version, value, operation))| (key, json!([version, value, operation])))
        .collect();
    json!({"clock": clock::CLOCK_NAME, "stats": stats, "peak_queue": peak_queue, "started_ns": started_ns,
        "generator_late": generator_late, "events": events, "events_dropped": dropped, "acknowledged": acknowledged})
}

fn main() -> io::Result<()> {
    let options = Options::parse();
    let workload = Arc::new(workload(&options)?);
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    if let Some(threads) = options.threads {
        runtime.worker_threads(threads);
    }
    let outcome = runtime.enable_all().build()?.block_on(workload.run())?;
    let report = report(outcome, options.history_capacity);
    std::fs::write(&options.output, serde_json::to_vec(&report).map_err(io::Error::other)?)
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;

    use bytes::Bytes;
    use http_body_util::BodyExt;
    use http_body_util::Full;
    use hyper::Request;
    use hyper::Response;
    use hyper::body::Incoming;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpListener;

    use super::*;

    /// Answer every `/write` as the leader would, with the value it sets and the next index.
    async fn leader(listener: TcpListener) {
        let index = Arc::new(AtomicU64::new(0));
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let index = index.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let index = index.clone();
                    async move {
                        let body = request.into_body().collect().await.unwrap().to_bytes();
                        let write: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        let next = index.fetch_add(1, Ordering::SeqCst) + 1;
                        let value = &write["Set"]["value"];
                        let reply = json!({"Ok": {"log_id": {"leader_id": {"term": 1, "node_id": 1}, "index": next},
                            "data": {"value": {"version": next, "value": value}}, "membership": null}});
                        Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(reply.to_string()))))
                    }
                });
                http1::Builder::new().serve_connection(TokioIo::new(stream), service).await.ok();
            });
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_short_run_accounts_every_write_in_its_window() -> io::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?.to_string();
        tokio::spawn(leader(listener));

        tracing::info!("run 400 writes/s for 0.1 s warmup and 0.5 s measured, keeping every write's history");
        let options = Options::parse_from([
            "bench-durable-load",
            "--leader",
            &address,
            "--leader-id",
            "1",
            "--origin-ns",
            &clock::monotonic_ns().to_string(),
            "--write-rate",
            "400",
            "--clients",
            "4",
            "--warmup",
            "0.1",
            "--seconds",
            "0.5",
            "--drain",
            "0.5",
            "--request-timeout",
            "1",
            "--queue-capacity",
            "64",
            "--keys",
            "8",
            "--payload-bytes",
            "4",
            "--hot-key-percent",
            "0",
            "--seed",
            "1",
            "--run-id",
            "t",
            "--history-every",
            "1",
            "--history-capacity",
            "1000",
            "--output",
            "/dev/null",
        ]);
        let outcome = Arc::new(workload(&options)?).run().await?;
        let report = report(outcome, options.history_capacity);

        tracing::info!("the 200 writes due in the window completed, and every write of the run was acknowledged");
        {
            let outcomes = &report["stats"]["outcomes"];
            assert_eq!(200, outcomes["offered"]);
            assert_eq!(200, outcomes["completed"]);
            assert_eq!(200, report["stats"]["latency"]["count"]);
            assert_eq!(
                240,
                report["events"].as_array().unwrap().len(),
                "warmup writes are kept too"
            );
            assert_eq!(8, report["acknowledged"].as_object().unwrap().len());
            assert_eq!(0, report["stats"]["oracle_error_count"]);
            assert_eq!(false, report["generator_late"]);
            assert!(
                report["started_ns"].as_u64() < Some(100_000_000),
                "it began within the warmup"
            );
            let event = &report["events"][0];
            assert_eq!("completed", event["outcome"]);
            assert!(event["completed_ns"].as_u64() >= event["attempt_invoked_ns"].as_u64());
        }
        Ok(())
    }

    #[test]
    fn only_the_newest_events_are_kept() {
        let mut stats = stats::Stats::default();
        for at in [30u64, 10, 20] {
            stats.events.push(json!({"attempt_invoked_ns": at}));
        }
        let outcome = Outcome {
            stats,
            peak_queue: 0,
            started_ns: 0,
            generator_late: false,
        };
        let report = report(outcome, 2);
        assert_eq!(
            json!([{"attempt_invoked_ns": 20}, {"attempt_invoked_ns": 30}]),
            report["events"]
        );
        assert_eq!(1, report["events_dropped"]);
    }
}
