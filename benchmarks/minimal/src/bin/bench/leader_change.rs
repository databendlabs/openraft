use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;
use bench_minimal::network::BenchRaft;
use bench_minimal::network::Router;
use bench_minimal::store::ClientRequest;
use bench_minimal::store::StateMachineStore;
use openraft::ServerState;
use openraft::metrics::WaitError;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::histogram::Histogram;
use super::request_sample::RequestSample;

/// The node that leads before the transfer.
pub(super) const OLD_LEADER: u64 = 0;
/// The node that leads after the transfer.
pub(super) const NEW_LEADER: u64 = 1;

/// How long a rejected client waits for the leader to change before it retries anyway.
const RETRY_DELAY: Duration = Duration::from_millis(1);
/// How long one transfer attempt may take before it is triggered again.
const ATTEMPT_TIMEOUT: Duration = Duration::from_millis(5);
/// How long the whole transfer may take.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10);

/// Lets clients follow leadership when it moves from node 0 to node 1 mid-run.
///
/// Clients send to the node they last saw as the leader. When a node rejects a request because it
/// is not the leader or is handing leadership over, the client waits until the new leader has
/// taken over, or for [`RETRY_DELAY`], and then retries on the current leader.
#[derive(Clone)]
pub(super) struct Leaders {
    router: Router,
    machines: Arc<BTreeMap<u64, Arc<StateMachineStore>>>,
    current: watch::Receiver<u64>,
    publish: Arc<watch::Sender<u64>>,
    reads: Arc<Mutex<ReadStats>>,
}

impl Leaders {
    /// `machines` holds the state machine of every node, for queries on the current leader.
    pub(super) fn new(router: Router, machines: BTreeMap<u64, Arc<StateMachineStore>>) -> Self {
        let (publish, current) = watch::channel(OLD_LEADER);
        Self {
            router,
            machines: Arc::new(machines),
            current,
            publish: Arc::new(publish),
            reads: Arc::new(Mutex::new(ReadStats::default())),
        }
    }

    /// The node that clients send requests to, and its handle.
    pub(super) fn current(&self) -> (u64, BenchRaft) {
        let id = *self.current.borrow();
        let raft = self.router.get_raft(id);
        (id, raft)
    }

    pub(super) fn machine(&self, node: u64) -> anyhow::Result<&StateMachineStore> {
        let machine = self.machines.get(&node).with_context(|| format!("no state machine for node {node}"))?;
        Ok(machine)
    }

    /// Waits after `tried` rejected a request, until the leader changes or [`RETRY_DELAY`] passes.
    pub(super) async fn retry_later(&self, tried: u64) {
        let mut current = self.current.clone();
        let changed = current.wait_for(|leader| *leader != tried);
        let _ = tokio::time::timeout(RETRY_DELAY, changed).await;
    }

    /// Preserve a logical write across leadership redirects.
    pub(super) async fn write_request(
        &self,
        request: ClientRequest,
        retries: &mut u64,
    ) -> anyhow::Result<openraft::raft::ClientWriteResponse<bench_minimal::store::TypeConfig>> {
        loop {
            let (node, raft) = self.current();
            let error = match raft.client_write(request.clone()).await {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            if error.forward_to_leader().is_none() {
                return Err(error.into());
            }
            *retries += 1;
            self.retry_later(node).await;
        }
    }

    /// Transfers leadership to [`NEW_LEADER`] `after` the epoch, and points clients at it once it
    /// has taken over.
    pub(super) fn transfer_after(&self, epoch: Instant, after: Duration) -> JoinHandle<anyhow::Result<LeaderChange>> {
        let leaders = self.clone();
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::from_std(epoch + after);
            tokio::time::sleep_until(deadline).await;
            let transferred_ns = nanos_since(epoch)?;
            let transfer = leaders.transfer();
            tokio::time::timeout(TRANSFER_TIMEOUT, transfer).await.context("leadership transfer timed out")??;
            let elected_ns = nanos_since(epoch)?;
            leaders.reads.lock().unwrap().elected_ns = Some(elected_ns);
            leaders.publish.send_replace(NEW_LEADER);
            Ok(LeaderChange {
                transferred_ns,
                elected_ns,
            })
        })
    }

    pub(super) fn record_read(&self, sample: &RequestSample) {
        let (Some(invoked), Some(node)) = (sample.invoked_ns, sample.node) else {
            return;
        };
        let completed = sample.scheduled_ns + sample.latency_ns;
        self.reads.lock().unwrap().record(invoked, completed, node);
    }

    pub(super) fn report(&self, change: &LeaderChange) -> Value {
        let reads = self.reads.lock().unwrap();
        change.make_report(&reads)
    }

    /// Triggers the transfer until the new leader takes over.
    ///
    /// The target ignores a transfer while its log is behind the old leader's; the old leader then
    /// stops proposing, so a later attempt finds the target caught up. A target that shuts down can
    /// never take over, so its shutdown ends the transfer at once.
    async fn transfer(&self) -> anyhow::Result<()> {
        let old = self.router.get_raft(OLD_LEADER);
        let new = self.router.get_raft(NEW_LEADER);
        loop {
            old.trigger().transfer_leader(NEW_LEADER).await?;
            let wait = new.wait(Some(ATTEMPT_TIMEOUT));
            match wait.state(ServerState::Leader, "new leader takes over").await {
                Ok(_) => return Ok(()),
                Err(WaitError::Timeout(..)) => {}
                Err(error @ WaitError::ShuttingDown) => {
                    return Err(error).with_context(|| format!("node {NEW_LEADER} shut down before it took over"));
                }
            }
        }
    }
}

/// When leadership moved, in nanoseconds since the arrival epoch.
pub(super) struct LeaderChange {
    transferred_ns: u64,
    elected_ns: u64,
}

#[derive(Default)]
struct ReadStats {
    elected_ns: Option<u64>,
    first: Option<u64>,
    first_second: Histogram,
}

impl ReadStats {
    fn record(&mut self, invoked: u64, completed: u64, node: u64) {
        let Some(elected) = self.elected_ns else {
            return;
        };
        if node == NEW_LEADER && completed >= elected {
            let after = completed - elected;
            self.first = Some(self.first.map_or(after, |first| first.min(after)));
        }
        let window = elected..elected.saturating_add(1_000_000_000);
        if window.contains(&invoked) {
            self.first_second.record(completed.saturating_sub(invoked));
        }
    }
}

impl LeaderChange {
    fn make_report(&self, reads: &ReadStats) -> Value {
        let samples = reads.first_second.count;
        let first_second = if samples == 0 {
            Value::Null
        } else {
            serde_json::json!({"samples":samples,"p50_ns":reads.first_second.percentile(50),"p99_ns":reads.first_second.percentile(99)})
        };
        serde_json::json!({"transferred_ns":self.transferred_ns,"elected_ns":self.elected_ns,
            "election_ns":self.elected_ns-self.transferred_ns,"first_read_after_election_ns":reads.first,
            "first_second_reads":first_second})
    }

    #[cfg(test)]
    fn report(&self, reads: &[(u64, u64, u64)]) -> Value {
        let mut stats = ReadStats {
            elected_ns: Some(self.elected_ns),
            ..Default::default()
        };
        for &(invoked, latency, node) in reads {
            stats.record(invoked, invoked + latency, node);
        }
        self.make_report(&stats)
    }
}

fn nanos_since(epoch: Instant) -> anyhow::Result<u64> {
    let nanos = epoch.elapsed().as_nanos();
    Ok(u64::try_from(nanos)?)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::time::Duration;
    use std::time::Instant;

    use bench_minimal::network::Router;
    use openraft::Config;
    use openraft::metrics::WaitError;

    use super::LeaderChange;
    use super::Leaders;
    use super::NEW_LEADER;
    use super::OLD_LEADER;

    /// Election, heartbeat and ticking stay off: only the transfer may move leadership.
    fn config() -> anyhow::Result<Arc<Config>> {
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..Default::default()
        };
        Ok(Arc::new(config.validate()?))
    }

    #[tokio::test]
    async fn transfer_points_clients_at_the_new_leader() -> anyhow::Result<()> {
        let mut router = Router::new();
        router.new_cluster(config()?, BTreeSet::from([0, 1, 2])).await?;
        let leaders = Leaders::new(router.clone(), BTreeMap::new());

        tracing::info!(from = OLD_LEADER, to = NEW_LEADER, "--- transfer leadership");
        {
            let change = leaders.transfer_after(Instant::now(), Duration::ZERO).await??;
            assert!(change.transferred_ns <= change.elected_ns);
            assert_eq!(NEW_LEADER, leaders.current().0);
        }

        for id in [0, 1, 2] {
            router.get_raft(id).shutdown().await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn transfer_to_a_shut_down_node_fails_with_its_shutdown() -> anyhow::Result<()> {
        let mut router = Router::new();
        router.new_cluster(config()?, BTreeSet::from([0, 1, 2])).await?;
        let leaders = Leaders::new(router.clone(), BTreeMap::new());

        tracing::info!(node = NEW_LEADER, "--- shut down the transfer target");
        router.get_raft(NEW_LEADER).shutdown().await?;

        tracing::info!(
            from = OLD_LEADER,
            to = NEW_LEADER,
            "--- the transfer fails with the target's shutdown"
        );
        {
            let Err(error) = leaders.transfer_after(Instant::now(), Duration::ZERO).await? else {
                panic!("a shut-down node took over leadership");
            };
            assert_eq!(Some(&WaitError::ShuttingDown), error.downcast_ref::<WaitError>());
            assert_eq!("node 1 shut down before it took over", error.to_string());
            assert_eq!(OLD_LEADER, leaders.current().0);
        }

        for id in [0, 2] {
            router.get_raft(id).shutdown().await?;
        }
        Ok(())
    }

    #[test]
    fn reads_are_measured_from_the_election() {
        let change = LeaderChange {
            transferred_ns: 1_000,
            elected_ns: 4_000,
        };
        let reads = [
            // Finished on the old leader after the election: not the first read on the new one.
            (3_000, 2_000, OLD_LEADER),
            // Started before the election, finished on the new leader after it.
            (3_500, 1_500, NEW_LEADER),
            (4_500, 100, NEW_LEADER),
            // Started after the first second.
            (1_000_004_000, 10, NEW_LEADER),
        ];
        let actual = change.report(&reads);
        let expected = serde_json::json!({
            "transferred_ns": 1_000, "elected_ns": 4_000, "election_ns": 3_000,
            "first_read_after_election_ns": 600,
            "first_second_reads": {"samples": 1, "p50_ns": 100, "p99_ns": 100},
        });
        assert_eq!(expected, actual);
    }
}
