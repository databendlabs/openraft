use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::Result;
use maplit::btreemap;
use maplit::btreeset;
use openraft::Config;
use openraft::Membership;
use openraft::ServerState;
use openraft::SnapshotPolicy;
use openraft::alias::AsyncRuntimeOf;
use openraft::entry::RaftPayload;
use openraft::timestamp::TimestampSource;
use openraft::timestamp::Timestamped;
use serde::Deserialize;
use serde::Serialize;

use crate::fixtures::custom_membership::TestCluster;
use crate::fixtures::custom_membership::cluster_config;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// A payload that stores application data, a membership and a timestamp in milliseconds.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
struct StampedPayload {
    data: Option<String>,
    membership: Option<Membership<u64, ()>>,
    time_ms: Option<u64>,
}

impl fmt::Display for StampedPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "data={:?}, time_ms={:?}", self.data, self.time_ms)
    }
}

impl RaftPayload for StampedPayload {
    type D = String;
    type Membership = Membership<u64, ()>;

    fn blank() -> Self {
        Self::default()
    }

    fn with_normal(mut self, data: String) -> Self {
        self.data = Some(data);
        self
    }

    fn with_membership(mut self, membership: Membership<u64, ()>) -> Self {
        self.membership = Some(membership);
        self
    }

    fn get_membership(&self) -> Option<Membership<u64, ()>> {
        self.membership.clone()
    }
}

impl Timestamped for StampedPayload {
    type Timestamp = u64;

    fn set_timestamp(&mut self, timestamp: u64) {
        self.time_ms = Some(timestamp);
    }

    fn get_timestamp(&self) -> Option<u64> {
        self.time_ms
    }
}

openraft::declare_raft_types!(
    TypeConfig:
        D = String,
        R = (),
        Node = (),
        Timestamp = u64,
        Payload = StampedPayload,
        AsyncRuntime = AsyncRuntimeOf<openraft_memstore::TypeConfig>,
);

/// A clock that stays at `time_ms` and returns at least `last`. It records the `last` of each
/// call.
#[derive(Clone)]
struct Clock {
    time_ms: u64,
    lasts: Arc<Mutex<Vec<Option<u64>>>>,
}

impl Clock {
    fn at(time_ms: u64) -> Self {
        Self {
            time_ms,
            lasts: Arc::default(),
        }
    }

    fn lasts(&self) -> Vec<Option<u64>> {
        self.lasts.lock().unwrap().clone()
    }
}

impl TimestampSource<u64> for Clock {
    fn now(&mut self, last: Option<&u64>) -> u64 {
        self.lasts.lock().unwrap().push(last.copied());
        last.map_or(self.time_ms, |last| self.time_ms.max(*last))
    }

    fn next(&mut self, prev: &u64) -> u64 {
        prev + 1
    }
}

/// The timestamps of the entries that `node_id` applied, in log order.
fn applied_timestamps(cluster: &TestCluster<TypeConfig>, node_id: u64) -> Vec<Option<u64>> {
    cluster.applied(node_id).iter().map(|entry| entry.get_timestamp()).collect()
}

/// A leader whose clock is behind continues from the greatest timestamp in its log: timestamps
/// never decrease in log order, and every node applies the same ones.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn entry_timestamps_do_not_decrease_across_leaders() -> Result<()> {
    // The clock of node 2 is 10 s ahead of that of node 0, and the clock of node 1 is 10 s behind.
    let clocks = btreemap! {
        0 => Clock::at(1_000_000),
        1 => Clock::at(990_000),
        2 => Clock::at(1_010_000),
    };
    let membership = Membership::new_with_defaults(vec![btreeset! {0, 1, 2}], []);
    let config = cluster_config(SnapshotPolicy::Never);
    let cluster = TestCluster::<TypeConfig>::start_with_timestamp_sources(config, membership, clocks.clone()).await?;

    tracing::info!("--- node 0 leads, and writes a at index 2");
    {
        cluster.raft(0).trigger().elect(false).await?;
        cluster.raft(0).wait(timeout()).applied_index(Some(1), "node 0 commits its blank entry").await?;
        cluster.raft(0).client_write("a".to_string()).await?;
        for node_id in [0, 1, 2] {
            cluster.raft(node_id).wait(timeout()).applied_index(Some(2), "apply a").await?;
        }
    }

    tracing::info!("--- node 2, whose clock is ahead, leads, and writes b at index 4");
    {
        cluster.raft(0).trigger().transfer_leader(2).await?;
        cluster.raft(2).wait(timeout()).state(ServerState::Leader, "node 2 leads").await?;
        cluster.raft(2).wait(timeout()).applied_index(Some(3), "node 2 commits its blank entry").await?;
        cluster.raft(2).client_write("b".to_string()).await?;
        for node_id in [0, 1, 2] {
            cluster.raft(node_id).wait(timeout()).applied_index(Some(4), "apply b").await?;
        }
    }

    tracing::info!("--- node 1, whose clock is behind, leads, and writes c at index 6");
    {
        cluster.raft(2).trigger().transfer_leader(1).await?;
        cluster.raft(1).wait(timeout()).state(ServerState::Leader, "node 1 leads").await?;
        cluster.raft(1).wait(timeout()).applied_index(Some(5), "node 1 commits its blank entry").await?;
        cluster.raft(1).client_write("c".to_string()).await?;
        for node_id in [0, 1, 2] {
            cluster.raft(node_id).wait(timeout()).applied_index(Some(6), "apply c").await?;
        }

        let first_last = clocks[&1].lasts().first().cloned();
        assert_eq!(
            Some(Some(1_010_000)),
            first_last,
            "node 1 starts from the time of node 2"
        );
    }

    tracing::info!("--- every node applies the same timestamps, which never decrease");
    {
        let want = vec![
            None,            // the membership entry that the fixture stores before the nodes start
            Some(1_000_000), // the blank entry of node 0
            Some(1_000_000), // a
            Some(1_010_000), // the blank entry of node 2
            Some(1_010_000), // b
            Some(1_010_000), // the blank entry of node 1
            Some(1_010_000), // c
        ];
        for node_id in [0, 1, 2] {
            assert_eq!(want, applied_timestamps(&cluster, node_id), "node {node_id}");
        }
    }

    Ok(())
}

/// A restarted leader continues from the timestamp of its last log entry, though its clock is
/// behind.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn restarted_leader_continues_from_its_last_entry() -> Result<()> {
    let membership = Membership::new_with_defaults(vec![btreeset! {0}], []);
    let config = Config {
        enable_leader_restore: Some(true),
        ..cluster_config(SnapshotPolicy::Never)
    };
    let sources = btreemap! {0 => Clock::at(1_000_000)};
    let cluster = TestCluster::<TypeConfig>::start_with_timestamp_sources(config, membership, sources).await?;

    tracing::info!("--- node 0 leads, and writes a at index 2");
    {
        cluster.raft(0).trigger().elect(false).await?;
        cluster.raft(0).wait(timeout()).applied_index(Some(1), "node 0 commits its blank entry").await?;
        cluster.raft(0).client_write("a".to_string()).await?;
        cluster.raft(0).wait(timeout()).applied_index(Some(2), "apply a").await?;
    }

    tracing::info!("--- node 0 restarts with a clock at 1 ms, restores its leadership, and stamps its blank entry");
    {
        let clock = Clock::at(1);
        cluster.restart_with_timestamp_source(0, clock.clone()).await?;
        cluster.raft(0).wait(timeout()).applied_index(Some(3), "apply the blank entry").await?;

        let first_last = clock.lasts().first().cloned();
        assert_eq!(
            Some(Some(1_000_000)),
            first_last,
            "the timestamp of entry 2 is the first last"
        );
        assert_eq!(Some(Some(1_000_000)), applied_timestamps(&cluster, 0).last().cloned());
    }

    Ok(())
}
