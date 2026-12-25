use std::sync::Arc;
use std::sync::Mutex;

use anyhow::Result;
use maplit::btreemap;
use maplit::btreeset;
use openraft::Config;
use openraft::EntryPayload;
use openraft::Membership;
use openraft::ServerState;
use openraft::SnapshotPolicy;
use openraft::alias::AsyncRuntimeOf;
use openraft::async_runtime::WatchReceiver;
use openraft::metrics::RaftMetrics;
use openraft::metrics::RaftServerMetrics;
use openraft::timestamp::TimestampSource;

use crate::fixtures::custom_membership::TestCluster;
use crate::fixtures::custom_membership::cluster_config;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

openraft::declare_raft_types!(
    /// Entries carry timestamps in milliseconds, `0` for none, with the default payload.
    TypeConfig:
        D = String,
        R = (),
        Node = (),
        Timestamp = u64,
        AsyncRuntime = AsyncRuntimeOf<openraft_memstore::TypeConfig>,
);

/// A clock that stays at `time_ms` and returns at least `last`. It records the `last` of each
/// call.
#[derive(Clone)]
struct Clock {
    time_ms: u64,
    lasts: Arc<Mutex<Vec<u64>>>,
}

impl Clock {
    fn at(time_ms: u64) -> Self {
        Self {
            time_ms,
            lasts: Arc::default(),
        }
    }

    fn lasts(&self) -> Vec<u64> {
        self.lasts.lock().unwrap().clone()
    }
}

impl TimestampSource<u64> for Clock {
    fn now(&mut self, last: &u64) -> u64 {
        self.lasts.lock().unwrap().push(*last);
        self.time_ms.max(*last)
    }

    fn next(&mut self, prev: &u64) -> u64 {
        prev + 1
    }
}

/// The timestamps of the entries that `node_id` applied, in log order.
fn applied_timestamps(cluster: &TestCluster<TypeConfig>, node_id: u64) -> Vec<u64> {
    cluster.applied(node_id).iter().map(|entry| entry.timestamp).collect()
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
        assert_eq!(Some(1_010_000), first_last, "node 1 starts from the time of node 2");
    }

    tracing::info!("--- every node applies the same timestamps, which never decrease");
    {
        let want = vec![
            0,         // the membership entry that the fixture stores before the nodes start
            1_000_000, // the blank entry of node 0
            1_000_000, // a
            1_010_000, // the blank entry of node 2
            1_010_000, // b
            1_010_000, // the blank entry of node 1
            1_010_000, // c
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
        cluster.restart(0, Some(clock.clone())).await?;
        cluster.raft(0).wait(timeout()).applied_index(Some(3), "apply the blank entry").await?;

        let first_last = clock.lasts().first().cloned();
        assert_eq!(
            Some(1_000_000),
            first_last,
            "the timestamp of entry 2 is the first last"
        );
        assert_eq!(Some(1_000_000), applied_timestamps(&cluster, 0).last().cloned());
    }

    Ok(())
}

/// A persisted applied watermark survives an unstamped tail and a restart.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn restarted_leader_recovers_the_applied_watermark() -> Result<()> {
    let membership = Membership::new_with_defaults(vec![btreeset! {0}], []);
    let config = Config {
        enable_leader_restore: Some(true),
        ..cluster_config(SnapshotPolicy::Never)
    };
    let sources = btreemap! {0 => Clock::at(1_000_000)};
    let cluster = TestCluster::<TypeConfig>::start_with_timestamp_sources(config, membership.clone(), sources).await?;

    tracing::info!(index = 2, "--- elect node 0 and apply a stamped membership");
    let membership_position = {
        let raft = cluster.raft(0);
        raft.trigger().elect(false).await?;
        raft.wait(timeout()).applied_index(Some(1), "apply the leader's blank entry").await?;
        let written = raft.append_membership(membership, EntryPayload::Blank, []).await?;
        let index = written.log_id.index();
        raft.wait(timeout()).applied_index(Some(index), "apply stamped membership").await?;
        let position = raft.with_raft_state(|state| state.membership_state.committed().cloned()).await?.unwrap();
        assert_eq!(written.log_id, position.log_id);
        assert_eq!(1_000_000, position.timestamp);
        position
    };

    tracing::info!(
        index = 3,
        "--- restart without a source so the last applied entry is unstamped"
    );
    {
        cluster.restart::<Clock>(0, None).await?;
        cluster.raft(0).wait(timeout()).applied_index(Some(3), "apply unstamped blank").await?;
        assert_eq!(Some(&0), applied_timestamps(&cluster, 0).last());
    }

    tracing::info!(
        index = 4,
        "--- restart with a behind clock and recover the prefix time and membership"
    );
    {
        let clock = Clock::at(1);
        cluster.restart(0, Some(clock.clone())).await?;
        let raft = cluster.raft(0);
        let metrics = raft.wait(timeout()).applied_index(Some(4), "apply recovered blank").await?;
        let membership = &metrics.membership;
        assert_eq!(Some(&membership_position), membership.last.as_deref());
        assert_eq!(Some(&membership_position), membership.committed.as_deref());
        let server = raft.server_metrics().borrow_watched().clone();
        assert_eq!(membership, &server.membership);
        assert_eq!(Some(&1_000_000), clock.lasts().first());
        assert_eq!(Some(&1_000_000), applied_timestamps(&cluster, 0).last());

        tracing::info!("--- round-trip the positions in both metrics JSON responses");
        {
            let json = serde_json::to_value(&metrics)?;
            assert_eq!(1_000_000, json["membership"]["last"]["timestamp"]);
            assert_eq!(1_000_000, json["membership"]["committed"]["timestamp"]);
            let decoded: RaftMetrics<TypeConfig> = serde_json::from_value(json)?;
            assert_eq!(metrics.membership, decoded.membership);

            let json = serde_json::to_value(&server)?;
            let decoded: RaftServerMetrics<TypeConfig> = serde_json::from_value(json)?;
            assert_eq!(server.membership, decoded.membership);
        }
    }

    Ok(())
}
