//! Arrivals on one thread, writes from `clients` Tokio tasks: `process_profile.py`'s `Runner` for
//! a writes-only run without faults.
//!
//! Arrival `k` is due `k / rate` seconds after the driver's origin. The generator thread sleeps
//! until each arrival is due and offers it to a queue of `queue_capacity` waiting writes, or counts
//! it `rejected` when the queue is full and `missed` when the window has ended. A worker takes the
//! next write and sends it to the leader's `/write`. After a failed attempt it looks for the
//! leader, then retries within 10 ms, until the write's deadline, as the Python driver does.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use reqwest::header::CONTENT_TYPE;
use serde_json::Value;
use serde_json::json;

use crate::clock;
use crate::leader::Leader;
use crate::plan::Plan;
use crate::stats::Stats;
use crate::stats::Window;

/// The longest pause between two attempts of one write, as in `process_profile.py`.
const RETRY_PAUSE_NS: u64 = 10_000_000;

/// One run's load, with times in nanoseconds since the driver's origin.
pub(crate) struct Workload {
    pub(crate) plan: Plan,
    pub(crate) window: Window,
    /// The driver's origin on the host's monotonic clock.
    pub(crate) origin_ns: u64,
    pub(crate) rate: f64,
    pub(crate) clients: usize,
    pub(crate) queue_capacity: usize,
    pub(crate) request_timeout_ns: u64,
    /// The node the writes go to; each history event names it as its target.
    pub(crate) leader: Leader,
}

/// What a run produced.
pub(crate) struct Outcome {
    pub(crate) stats: Stats,
    /// The most writes that waited in the queue at once.
    pub(crate) peak_queue: usize,
    /// When the generator began, since the driver's origin: arrivals due before it go out late.
    pub(crate) started_ns: u64,
    /// Whether the generator finished its arrivals only after the drain deadline.
    pub(crate) generator_late: bool,
}

impl Workload {
    pub(crate) async fn run(self: Arc<Self>) -> io::Result<Outcome> {
        let (arrivals, queue) = flume::bounded(self.queue_capacity);
        let client = reqwest::Client::builder().no_proxy().tcp_nodelay(true).build().map_err(io::Error::other)?;
        let workers: Vec<_> = (0..self.clients)
            .map(|_| tokio::spawn(self.clone().worker(queue.clone(), client.clone())))
            .collect();
        drop(queue);

        let generator = self.clone();
        let (mut stats, peak_queue, started_ns, generator_late) =
            tokio::task::spawn_blocking(move || generator.generate(arrivals)).await.map_err(io::Error::other)?;
        for worker in workers {
            stats.merge(worker.await.map_err(io::Error::other)?);
        }
        Ok(Outcome {
            stats,
            peak_queue,
            started_ns,
            generator_late,
        })
    }

    /// Nanoseconds since the driver's origin.
    fn now(&self) -> u64 {
        clock::monotonic_ns().saturating_sub(self.origin_ns)
    }

    /// When arrival `operation` is due.
    fn due(&self, operation: u64) -> u64 {
        (operation as f64 * 1e9 / self.rate) as u64
    }

    /// Offer every arrival of the window to `arrivals`; return the generator's own accounting, the
    /// queue's peak, when it began and whether it ran past the drain deadline. Dropping `arrivals`
    /// at the end lets the workers finish.
    fn generate(&self, arrivals: flume::Sender<(u64, u64)>) -> (Stats, usize, u64, bool) {
        let started = self.now();
        let mut stats = Stats::default();
        let mut peak = 0;
        let mut operation = 0;
        loop {
            let due = self.due(operation);
            if due >= self.window.end {
                break;
            }
            let now = self.now();
            if now >= self.window.end {
                stats.outcome(&self.window, due, None, now, "missed");
            } else {
                if due > now {
                    std::thread::sleep(Duration::from_nanos(due - now));
                }
                match arrivals.try_send((operation, due)) {
                    Ok(()) => peak = peak.max(arrivals.len()),
                    Err(flume::TrySendError::Full(_)) => stats.outcome(&self.window, due, None, self.now(), "rejected"),
                    Err(flume::TrySendError::Disconnected(_)) => break,
                }
            }
            operation += 1;
        }
        let late = self.now() > self.window.deadline;
        (stats, peak, started, late)
    }

    async fn worker(self: Arc<Self>, queue: flume::Receiver<(u64, u64)>, client: reqwest::Client) -> Stats {
        let mut stats = Stats::default();
        while let Ok((operation, due)) = queue.recv_async().await {
            let now = self.now();
            if now >= self.window.deadline {
                stats.outcome(&self.window, due, None, now, "pending_at_drain_deadline");
            } else if now >= due + self.request_timeout_ns {
                stats.outcome(&self.window, due, None, now, "timed_out_before_dispatch");
            } else {
                self.write(&client, &mut stats, operation, due).await;
            }
        }
        stats
    }

    /// Send write `operation` until it succeeds or its deadline passes, and account it.
    async fn write(&self, client: &reqwest::Client, stats: &mut Stats, operation: u64, due: u64) {
        let deadline = (due + self.request_timeout_ns).min(self.window.deadline);
        let key = self.plan.key(operation);
        let value = self.plan.value(operation);
        let body = Bytes::from(json!({"Set": {"key": key, "value": value}}).to_string());
        let sampled = self.plan.sampled(operation);
        let mut invoked = None;
        let mut retries = 0u64;
        let mut outcome = "timed_out_before_dispatch";

        loop {
            let now = self.now();
            if now >= deadline {
                break;
            }
            let first = *invoked.get_or_insert(now);
            stats.attempt("submitted");
            stats.count_attempt("retry_attempts", retries > 0);
            let (target, address) = self.leader.current();
            let mut event = json!({"kind": "write", "operation": operation, "key": key, "invoked_ns": first,
                "attempt": retries, "scheduled_ns": due, "attempt_invoked_ns": now, "target": target});

            match self.send(client, address, body.clone(), deadline).await {
                Ok(response) => {
                    match written(&response, &value) {
                        Ok(version) => {
                            stats.acknowledge(key.clone(), version, value.clone(), operation);
                            outcome = "completed";
                            event["log_id"] = response["log_id"].clone();
                            event["value"] = response["data"]["value"].clone();
                            event["outcome"] = json!(outcome);
                            event["completed_ns"] = json!(self.now());
                            if sampled {
                                stats.events.push(event);
                            }
                        }
                        Err(error) => {
                            outcome = "oracle_violation";
                            event["outcome"] = json!(outcome);
                            event["error"] = json!(error);
                            stats.oracle_error(error);
                            stats.events.push(event);
                        }
                    }
                    break;
                }
                Err(error) => {
                    event["outcome"] = json!("uncertain");
                    event["error"] = json!(error);
                    event["completed_ns"] = json!(self.now());
                    let remaining = Duration::from_nanos(deadline.saturating_sub(self.now()));
                    if let Err(discovery) = self.leader.discover(client, tokio::time::Instant::now() + remaining).await
                    {
                        event["leader_discovery_error"] = json!(discovery);
                    }
                    if sampled {
                        stats.events.push(event);
                    }
                    stats.attempt("availability_errors");
                    stats.attempt("uncertain_attempts");
                    retries += 1;
                    outcome = "timed_out_uncertain";
                    let pause = deadline.saturating_sub(self.now()).min(RETRY_PAUSE_NS);
                    tokio::time::sleep(Duration::from_nanos(pause)).await;
                }
            }
        }

        let finished = self.now();
        if outcome != "completed" && finished >= self.window.deadline {
            outcome = "pending_at_drain_deadline";
        }
        stats.outcome(&self.window, due, invoked, finished, outcome);
    }

    /// Post `body` to `/write` of the node at `address` and return the `Ok` of its reply, or why
    /// there is none.
    async fn send(&self, client: &reqwest::Client, address: &str, body: Bytes, deadline: u64) -> Result<Value, String> {
        let timeout = Duration::from_nanos(deadline.saturating_sub(self.now()));
        let url = format!("http://{address}/write");
        let request = client.post(url).header(CONTENT_TYPE, "application/json").body(body);
        let response = request.timeout(timeout).send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let data = response.bytes().await.map_err(|e| e.to_string())?;
        if self.now() >= deadline {
            return Err("HTTP response completed after its logical deadline".into());
        }
        if status != reqwest::StatusCode::OK {
            let head = String::from_utf8_lossy(&data[..data.len().min(300)]).into_owned();
            return Err(format!("HTTP {}: {head}", status.as_u16()));
        }
        let reply: Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        match reply.get("Ok") {
            Some(ok) => Ok(ok.clone()),
            None => Err(format!("application error: {reply}")),
        }
    }
}

/// The version that `response` gives the value this write set, or an oracle error when it carries
/// another value.
fn written(response: &Value, value: &str) -> Result<u64, String> {
    let written = &response["data"]["value"];
    match (written["value"].as_str(), written["version"].as_u64()) {
        (Some(got), Some(version)) if got == value => Ok(version),
        _ => Err("write response does not match its logical operation".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_response_must_carry_the_written_value() {
        let response = json!({"log_id": {"index": 9}, "data": {"value": {"version": 3, "value": "r:5:x"}}});
        assert_eq!(Ok(3), written(&response, "r:5:x"));

        let other = json!({"data": {"value": {"version": 3, "value": "r:6:x"}}});
        assert!(written(&other, "r:5:x").is_err());
        let none = json!({"data": {"value": null}});
        assert!(written(&none, "r:5:x").is_err());
    }
}
