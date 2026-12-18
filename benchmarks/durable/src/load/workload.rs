//! Arrivals on one thread per kind of operation, operations from Tokio tasks:
//! `process_profile.py`'s `Runner`.
//!
//! Writes and reads each have their own arrivals, backlog and workers. Arrival `k` of a kind is
//! due `k / rate` seconds after the driver's origin. Its generator thread sleeps until the arrival
//! is due and offers it to an idle worker, or to a backlog of `queue_capacity` waiting operations
//! when none is idle ([`Dispatcher`]). It counts the arrival `rejected` when the backlog is full
//! and `missed` when the window has ended. A worker takes the next operation and sends it: a write
//! to the leader's `/write`, a read to the leader's `/linearizable_read`, or to `/follower_read` of
//! the `--read-on-follower` node. After a failed attempt it looks for the leader, then retries
//! within 10 ms, until the operation's deadline, as the Python driver does.
//!
//! A read must return its key's newest write acknowledged before the read was first sent, or a
//! newer one, so each writer records an acknowledgement in [`Acknowledged`] as soon as it arrives.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use reqwest::header::CONTENT_TYPE;
use serde_json::Value;
use serde_json::json;

use crate::acknowledged::Acknowledged;
use crate::acknowledged::Acknowledgement;
use crate::clock;
use crate::dispatch::Arrivals;
use crate::dispatch::Dispatcher;
use crate::kind::Kind;
use crate::leader::Leader;
use crate::plan::Plan;
use crate::stats::Stats;
use crate::stats::Window;

/// The longest pause between two attempts of one operation, as in `process_profile.py`.
const RETRY_PAUSE_NS: u64 = 10_000_000;

/// How fast one kind of operation arrives and how many workers send it; a rate of 0 sends none.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Load {
    pub(crate) rate: f64,
    pub(crate) clients: usize,
}

/// One run's load, with times in nanoseconds since the driver's origin.
pub(crate) struct Workload {
    pub(crate) plan: Plan,
    pub(crate) window: Window,
    /// The driver's origin on the host's monotonic clock.
    pub(crate) origin_ns: u64,
    pub(crate) writes: Load,
    pub(crate) reads: Load,
    /// The node whose `/follower_read` serves the reads, and its API address; without it, reads
    /// go to the leader's `/linearizable_read`.
    pub(crate) read_on_follower: Option<(u64, String)>,
    /// The capacity of each kind's backlog.
    pub(crate) queue_capacity: usize,
    pub(crate) request_timeout_ns: u64,
    /// The node the writes, and reads without `read_on_follower`, go to; each history event names
    /// the node it went to as its target.
    pub(crate) leader: Leader,
    pub(crate) acknowledged: Acknowledged,
}

/// What one kind of operation produced.
#[derive(Debug, Default)]
pub(crate) struct Produced {
    pub(crate) stats: Stats,
    /// The most operations that waited in the backlog at once. An arrival handed straight to an
    /// idle worker does not count.
    pub(crate) peak_queue: usize,
}

/// What a run produced.
pub(crate) struct Outcome {
    pub(crate) writes: Produced,
    pub(crate) reads: Produced,
    /// When the last generator began, since the driver's origin: arrivals due before it go out
    /// late.
    pub(crate) started_ns: u64,
    /// Whether a generator finished its arrivals only after the drain deadline.
    pub(crate) generator_late: bool,
}

/// What one generator produced, when it began and whether it ran past the drain deadline.
struct Generated {
    produced: Produced,
    started_ns: u64,
    late: bool,
}

impl Workload {
    pub(crate) async fn run(self: Arc<Self>) -> io::Result<Outcome> {
        let client = reqwest::Client::builder().no_proxy().tcp_nodelay(true).build().map_err(io::Error::other)?;
        let (writes, reads) = tokio::try_join!(
            self.clone().send_all(Kind::Write, client.clone()),
            self.clone().send_all(Kind::Read, client),
        )?;
        let generated = || writes.iter().chain(&reads);
        let started_ns = generated().map(|generated| generated.started_ns).max().unwrap_or(0);
        let generator_late = generated().any(|generated| generated.late);
        Ok(Outcome {
            writes: writes.map(|generated| generated.produced).unwrap_or_default(),
            reads: reads.map(|generated| generated.produced).unwrap_or_default(),
            started_ns,
            generator_late,
        })
    }

    fn load(&self, kind: Kind) -> Load {
        match kind {
            Kind::Write => self.writes,
            Kind::Read => self.reads,
        }
    }

    /// Send every operation of `kind` from its own backlog and workers; `None` when its rate is 0.
    async fn send_all(self: Arc<Self>, kind: Kind, client: reqwest::Client) -> io::Result<Option<Generated>> {
        let load = self.load(kind);
        if load.rate == 0.0 {
            return Ok(None);
        }
        let (dispatcher, arrivals) = Dispatcher::new(self.queue_capacity);
        let workers: Vec<_> = (0..load.clients)
            .map(|_| tokio::spawn(self.clone().worker(kind, arrivals.clone(), client.clone())))
            .collect();
        drop(arrivals);

        let generator = self.clone();
        let mut generated = tokio::task::spawn_blocking(move || generator.generate(load.rate, dispatcher))
            .await
            .map_err(io::Error::other)?;
        for worker in workers {
            generated.produced.stats.merge(worker.await.map_err(io::Error::other)?);
        }
        Ok(Some(generated))
    }

    /// Nanoseconds since the driver's origin.
    fn now(&self) -> u64 {
        clock::monotonic_ns().saturating_sub(self.origin_ns)
    }

    /// Offer every arrival of the window, at `rate` per second, to `dispatcher`. Finishing it at
    /// the end hands out its backlog and lets the workers finish.
    fn generate(&self, rate: f64, mut dispatcher: Dispatcher<(u64, u64)>) -> Generated {
        let started_ns = self.now();
        let mut produced = Produced::default();
        let mut operation = 0;
        loop {
            let due = (operation as f64 * 1e9 / rate) as u64;
            if due >= self.window.end {
                break;
            }
            let now = self.now();
            if now >= self.window.end {
                produced.stats.outcome(&self.window, due, None, now, "missed");
            } else {
                if due > now {
                    dispatcher.wait_for(Duration::from_nanos(due - now));
                }
                match dispatcher.offer((operation, due)) {
                    Ok(()) => produced.peak_queue = produced.peak_queue.max(dispatcher.backlog()),
                    Err(_) => produced.stats.outcome(&self.window, due, None, self.now(), "rejected"),
                }
            }
            operation += 1;
        }
        let late = self.now() > self.window.deadline;
        dispatcher.finish();
        Generated {
            produced,
            started_ns,
            late,
        }
    }

    async fn worker(self: Arc<Self>, kind: Kind, arrivals: Arrivals<(u64, u64)>, client: reqwest::Client) -> Stats {
        let mut stats = Stats::default();
        while let Some((operation, due)) = arrivals.next().await {
            let now = self.now();
            if now >= self.window.deadline {
                stats.outcome(&self.window, due, None, now, "pending_at_drain_deadline");
            } else if now >= due + self.request_timeout_ns {
                stats.outcome(&self.window, due, None, now, "timed_out_before_dispatch");
            } else {
                self.operation(kind, &client, &mut stats, operation, due).await;
            }
        }
        stats
    }

    /// The node that operations of `kind` go to now, its API address and the route.
    fn destination(&self, kind: Kind) -> (u64, &str, &'static str) {
        match (kind, &self.read_on_follower) {
            (Kind::Read, Some((id, address))) => (*id, address, "/follower_read"),
            (Kind::Read, None) => {
                let (id, address) = self.leader.current();
                (id, address, "/linearizable_read")
            }
            (Kind::Write, _) => {
                let (id, address) = self.leader.current();
                (id, address, "/write")
            }
        }
    }

    /// Send operation `operation` of `kind` until it succeeds or its deadline passes, and account
    /// it, as `Operation.run()` does.
    async fn operation(&self, kind: Kind, client: &reqwest::Client, stats: &mut Stats, operation: u64, due: u64) {
        let deadline = (due + self.request_timeout_ns).min(self.window.deadline);
        let index = self.plan.key_index(operation);
        let key = self.plan.key(index);
        let body = match kind {
            Kind::Write => json!({"Set": {"key": key, "value": self.plan.value(operation)}}),
            Kind::Read => json!(key),
        };
        let body = Bytes::from(body.to_string());
        let sampled = self.plan.sampled(kind, operation);
        let mut invoked = None;
        // The newest write of the key acknowledged when a read was first sent.
        let mut required = None;
        let mut retries = 0u64;
        let mut outcome = "timed_out_before_dispatch";

        loop {
            let now = self.now();
            if now >= deadline {
                break;
            }
            if invoked.is_none() {
                invoked = Some(now);
                required = if kind == Kind::Read {
                    self.acknowledged.get(index)
                } else {
                    None
                };
            }
            stats.attempt("submitted");
            stats.count_attempt("retry_attempts", retries > 0);
            let (target, address, path) = self.destination(kind);
            let mut event = json!({"kind": kind.name(), "operation": operation, "key": key, "invoked_ns": invoked,
                "attempt": retries, "scheduled_ns": due, "attempt_invoked_ns": now, "target": target});

            match self.send(client, address, path, body.clone(), deadline).await {
                Ok(response) => {
                    match self.answered(kind, operation, required, &response, &mut event) {
                        Ok(()) => {
                            outcome = "completed";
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
                    // A write that failed may still have been applied; a read changes nothing.
                    let uncertain = kind == Kind::Write;
                    event["outcome"] = json!(if uncertain { "uncertain" } else { "availability_error" });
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
                    stats.count_attempt("uncertain_attempts", uncertain);
                    retries += 1;
                    outcome = if uncertain { "timed_out_uncertain" } else { "timed_out" };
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

    /// Check `response`, the `Ok` of a reply to operation `operation` of `kind`, and add what it
    /// carries to `event`. A write's value must be the one it set, and is acknowledged; a read's
    /// must pass `Plan::check_value()` against `required`. Return the oracle error otherwise.
    fn answered(
        &self,
        kind: Kind,
        operation: u64,
        required: Option<Acknowledgement>,
        response: &Value,
        event: &mut Value,
    ) -> Result<(), String> {
        let index = self.plan.key_index(operation);
        match kind {
            Kind::Write => {
                let version = written(response, &self.plan.value(operation))?;
                self.acknowledged.acknowledge(index, Acknowledgement { version, operation });
                event["log_id"] = response["log_id"].clone();
                event["value"] = response["data"]["value"].clone();
            }
            Kind::Read => {
                let value = &response["value"];
                self.plan.check_value(index, value, required)?;
                event["value"] = value.clone();
                event["required_version"] = json!(required.map_or(0, |required| required.version));
            }
        }
        Ok(())
    }

    /// Post `body` to `path` of the node at `address` and return the `Ok` of its reply, or why
    /// there is none.
    async fn send(
        &self,
        client: &reqwest::Client,
        address: &str,
        path: &str,
        body: Bytes,
        deadline: u64,
    ) -> Result<Value, String> {
        let timeout = Duration::from_nanos(deadline.saturating_sub(self.now()));
        let url = format!("http://{address}{path}");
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
