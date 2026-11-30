use std::time::Duration;

use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::ServerState;
use openraft::SnapshotPolicy;
use openraft::async_runtime::WatchReceiver;
use openraft::impls::ChangeMembers;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::expect_timeout;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// How long a case watches to see that no purge runs.
const NO_PURGE: Duration = Duration::from_millis(300);

/// A leader that removes a learner closes the learner's replication stream, while a log read of
/// the stream still runs on the transport's task. The leader purges no log until the read has
/// returned: the purge waits for the read, then runs, and the read succeeds.
///
/// The log store fails a held read whose logs were purged while it waited, as a store fails whose
/// purge removes what a running read uses, and RaftCore would stop on that storage error.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn purge_waits_for_the_read_of_a_removed_learners_stream() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        // Purge only what this case asks for, and all of it.
        snapshot_policy: SnapshotPolicy::Never,
        max_in_snapshot_log_to_keep: 0,
        ..Default::default()
    };
    let mut router = RaftRouter::builder(config)?.pulled_append().build();

    tracing::info!("--- initialize a 3-node cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;
    let n0 = router.get_raft_handle(&0)?;
    let (log0, _sm0) = router.get_storage_handle(&0)?;

    tracing::info!(
        log_index,
        "--- add learner 3: node 0's stream to it reads node 0's log from the start, and the read is held"
    );
    let read = {
        // The voters have every log through `log_index`, so only the stream to node 3 reads one.
        let read = log0.pause_reads_up_to(log_index);
        router.new_raft_node(3).await?;
        n0.add_learner(3, (), false).await?;
        log_index += 1;
        read.entered().await;
        read
    };

    tracing::info!(
        log_index,
        "--- remove learner 3: node 0 closes the stream while its read waits"
    );
    {
        n0.change_membership(ChangeMembers::RemoveNodes(btreeset! {3}), false).await?;
        log_index += 1;
    }

    let snapshot = log_id(1, 0, log_index);

    tracing::info!(
        log_index,
        "--- node 0 snapshots its log and asks to purge it: the purge waits for the read"
    );
    {
        n0.trigger().snapshot().await?;
        router.wait(&0).snapshot(snapshot, "node 0 built the snapshot").await?;
        n0.trigger().purge_log(log_index).await?;

        let purged = router.wait_with_timeout(&0, NO_PURGE).purged(Some(snapshot), "no purge yet").await;
        expect_timeout(purged)?;
    }

    tracing::info!(log_index, "--- release the read: node 0 purges, and still leads");
    {
        read.release();
        router.wait(&0).purged(Some(snapshot), "node 0 purges once the read returned").await?;
        router.wait(&0).state(ServerState::Leader, "node 0 still leads").await?;
    }

    Ok(())
}

/// A leader that steps down closes its replication streams, while a log read of one still runs on
/// the transport's task. As a follower, the node purges no log until the read has returned: the
/// purge waits for the read, then runs, and the read succeeds.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn purge_waits_for_the_read_of_a_stream_closed_by_stepping_down() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        // Purge only what this case asks for, and all of it.
        snapshot_policy: SnapshotPolicy::Never,
        max_in_snapshot_log_to_keep: 0,
        ..Default::default()
    };
    let mut router = RaftRouter::builder(config)?.pulled_append().build();

    tracing::info!("--- initialize a 3-node cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;
    let n0 = router.get_raft_handle(&0)?;
    let (log0, _sm0) = router.get_storage_handle(&0)?;

    tracing::info!(
        log_index,
        "--- add learner 3: node 0's stream to it reads node 0's log from the start, and the read is held"
    );
    let read = {
        // The voters have every log through `log_index`, so only the stream to node 3 reads one.
        let read = log0.pause_reads_up_to(log_index);
        router.new_raft_node(3).await?;
        n0.add_learner(3, (), false).await?;
        log_index += 1;
        read.entered().await;
        read
    };

    tracing::info!(
        log_index,
        "--- node 0 hands leadership to node 1 and closes its streams while the read waits"
    );
    {
        n0.trigger().transfer_leader(1).await?;
        router.wait(&1).state(ServerState::Leader, "node 1 leads").await?;
        log_index += 1;
        router.wait(&0).applied_index(Some(log_index), "node 0 applies node 1's first log").await?;
        router.wait(&0).current_leader(1, "node 0 follows node 1").await?;
    }

    let snapshot = log_id(2, 1, log_index);

    tracing::info!(
        log_index,
        "--- node 0 snapshots its log and asks to purge it: the purge waits for the read"
    );
    {
        n0.trigger().snapshot().await?;
        router.wait(&0).snapshot(snapshot, "node 0 built the snapshot").await?;
        n0.trigger().purge_log(log_index).await?;

        let purged = router.wait_with_timeout(&0, NO_PURGE).purged(Some(snapshot), "no purge yet").await;
        expect_timeout(purged)?;
    }

    tracing::info!(
        log_index,
        "--- release the read: node 0 purges, and still follows node 1"
    );
    {
        read.release();
        router.wait(&0).purged(Some(snapshot), "node 0 purges once the read returned").await?;
        router.wait(&0).current_leader(1, "node 0 still follows node 1").await?;
    }

    Ok(())
}

/// A purge that waits for the read of a closed stream holds back no write behind it: the leader
/// appends, replicates and commits a client write while the purge waits, then purges once the read
/// has returned.
///
/// The purge stays inside the stored log, so it waits in the postponed queue of the engine output
/// instead of at the front of the command queue.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn write_commits_while_a_purge_waits_for_a_read() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        // The leader lease lasts `election_timeout_max`: keep it valid for the write, which no
        // heartbeat precedes.
        election_timeout_min: 10_000,
        election_timeout_max: 10_001,
        // Purge only what this case asks for, and all of it.
        snapshot_policy: SnapshotPolicy::Never,
        max_in_snapshot_log_to_keep: 0,
        ..Default::default()
    };
    let mut router = RaftRouter::builder(config)?.pulled_append().build();

    tracing::info!("--- initialize a 3-node cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;
    let n0 = router.get_raft_handle(&0)?;
    let (log0, _sm0) = router.get_storage_handle(&0)?;

    tracing::info!(
        log_index,
        "--- add learner 3, whose stream reads node 0's log from the start, and remove it while the read is held"
    );
    let read = {
        // The voters have every log through `log_index`, so only the stream to node 3 reads one.
        let read = log0.pause_reads_up_to(log_index);
        router.new_raft_node(3).await?;
        n0.add_learner(3, (), false).await?;
        log_index += 1;
        read.entered().await;

        n0.change_membership(ChangeMembers::RemoveNodes(btreeset! {3}), false).await?;
        log_index += 1;
        read
    };

    let snapshot = log_id(1, 0, log_index);

    tracing::info!(
        log_index,
        "--- node 0 snapshots its log and asks to purge it: the purge waits for the read"
    );
    {
        n0.trigger().snapshot().await?;
        router.wait(&0).snapshot(snapshot, "node 0 built the snapshot").await?;
        n0.trigger().purge_log(log_index).await?;

        let purged = router.wait_with_timeout(&0, NO_PURGE).purged(Some(snapshot), "no purge yet").await;
        expect_timeout(purged)?;
    }

    tracing::info!(
        log_index,
        "--- node 0 commits a write behind the waiting purge, which still waits"
    );
    {
        let response = TypeConfig::timeout(WAIT_TIMEOUT, router.client_request(0, "foo", 1)).await??;
        log_index += 1;
        assert_eq!(log_index, response.log_id.index());
        router.wait_applied_at_least([0, 1, 2], log_index, "every voter applies the write").await?;

        let purged = n0.metrics().borrow_watched().purged;
        assert!(purged < Some(snapshot), "the purge still waits, purged: {:?}", purged);
    }

    tracing::info!(log_index, "--- release the read: node 0 purges, and still leads");
    {
        read.release();
        router.wait(&0).purged(Some(snapshot), "node 0 purges once the read returned").await?;
        router.wait(&0).state(ServerState::Leader, "node 0 still leads").await?;
    }

    Ok(())
}

/// A purge past the last log blocks later log writes and supersedes an earlier postponed purge.
///
/// Node 0 queues a postponable purge while a closed stream read is held, transfers leadership to
/// node 1, falls behind, and then installs a snapshot past its last log. That install produces a
/// non-postponable purge that waits at the front of the main queue while the earlier purge waits
/// in `postponed_commands`. Later appends wait behind the blocking purge until the read finishes;
/// once released, the blocking purge runs, the writes apply without holes, and the earlier
/// postponed purge is skipped without moving purge progress backward.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn blocking_purge_holds_writes_and_supersedes_postponed_purge() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        // Keep the leader lease valid across writes with heartbeats disabled.
        election_timeout_min: 10_000,
        election_timeout_max: 10_001,
        snapshot_policy: SnapshotPolicy::Never,
        max_in_snapshot_log_to_keep: 0,
        ..Default::default()
    };
    let mut router = RaftRouter::builder(config)?.pulled_append().build();

    tracing::info!("--- initialize a 3-node cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;
    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;
    let (log0, _sm0) = router.get_storage_handle(&0)?;

    tracing::info!(
        log_index,
        "--- add learner 3, hold its log read on node 0, and remove it so a lingering stream stays open"
    );
    let read = {
        let read = log0.pause_reads_up_to(log_index);
        router.new_raft_node(3).await?;
        n0.add_learner(3, (), false).await?;
        log_index += 1;
        read.entered().await;

        n0.change_membership(ChangeMembers::RemoveNodes(btreeset! {3}), false).await?;
        log_index += 1;
        read
    };

    let early_snapshot = log_id(1, 0, log_index);

    tracing::info!(
        log_index,
        "--- node 0 snapshots and triggers a postponable purge, which moves to postponed_commands"
    );
    {
        n0.trigger().snapshot().await?;
        router.wait(&0).snapshot(early_snapshot, "node 0 built the early snapshot").await?;
        n0.trigger().purge_log(log_index).await?;

        let purged = router.wait_with_timeout(&0, NO_PURGE).purged(Some(early_snapshot), "no purge yet").await;
        expect_timeout(purged)?;
    }

    tracing::info!(
        log_index,
        "--- transfer leadership to node 1 while node 0's early purge is postponed"
    );
    {
        n0.trigger().transfer_leader(1).await?;
        router.wait(&1).state(ServerState::Leader, "node 1 leads").await?;
        log_index += 1;
        router.wait_applied_at_least([0, 1, 2], log_index, "all voters apply node 1's blank log").await?;
        router.wait(&0).current_leader(1, "node 0 follows node 1").await?;
    }

    tracing::info!(
        log_index,
        "--- isolate node 0; node 1 advances, snapshots, and purges so node 0 must catch up via snapshot"
    );
    let late_snapshot = {
        router.set_network_error(0, true);

        router.client_request(1, "foo", 1).await?;
        router.client_request(1, "foo", 2).await?;
        log_index += 2;
        router.wait_applied_at_least([1, 2], log_index, "voters 1 and 2 apply the writes").await?;

        let snap = log_id(2, 1, log_index);
        n1.trigger().snapshot().await?;
        router.wait(&1).snapshot(snap, "node 1 built the late snapshot").await?;
        n1.trigger().purge_log(log_index).await?;
        router.wait(&1).purged(Some(snap), "node 1 purged up to the late snapshot").await?;
        snap
    };

    tracing::info!(
        log_index,
        "--- reconnect node 0: snapshot install queues a blocking purge past node 0's last log"
    );
    {
        router.set_network_error(0, false);
        router.wait(&0).snapshot(late_snapshot, "node 0 installed the late snapshot").await?;
    }

    tracing::info!(
        log_index,
        "--- node 1 commits another write: node 0 holds it behind the blocking purge while the read waits"
    );
    {
        let response = router.client_request(1, "foo", 3).await?;
        log_index += 1;
        assert_eq!(log_index, response.log_id.index());
        router
            .wait_applied_at_least([1, 2], log_index, "voters 1 and 2 apply the post-snapshot write")
            .await?;

        let applied = router
            .wait_with_timeout(&0, NO_PURGE)
            .applied_index(Some(log_index), "node 0 holds writes behind the blocking purge")
            .await;
        expect_timeout(applied)?;

        let purged = n0.metrics().borrow_watched().purged;
        assert!(purged < Some(early_snapshot), "no purge ran yet, purged: {:?}", purged);
    }

    tracing::info!(
        log_index,
        "--- release the read: node 0 runs the blocking purge, applies the held write, and skips the superseded early purge"
    );
    {
        read.release();
        router.wait(&0).purged(Some(late_snapshot), "node 0 purged through the late snapshot").await?;
        router
            .wait(&0)
            .applied_index(Some(log_index), "node 0 applies the write after the blocking purge")
            .await?;
        router.wait(&0).current_leader(1, "node 0 still follows node 1").await?;
    }

    Ok(())
}
