use std::sync::Arc;

use maplit::btreeset;
use maplit::hashmap;
use openraft::Config;
use openraft::Membership;
use openraft::Raft;
use openraft::RaftLogReader;
use openraft::alias::AtLogPositionOf;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftStateMachine;

use crate::fixtures::Node;
use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// Test transient (in-memory) state machine recovery with persistent snapshot.
///
/// A transient state machine does not persist on each apply() but has persistent snapshots.
/// On restart, in-memory state is lost but can be recovered by:
/// 1. Installing the last persistent snapshot to restore to snapshot position
/// 2. Re-applying logs from snapshot position to committed position
///
/// This test uses a single-node cluster to ensure recovery happens through local
/// snapshot installation and log re-application, not through replication from a leader.
///
/// Steps:
/// 1. Creates a single-node cluster that keeps no log covered by a snapshot
/// 2. Writes logs, creates a persistent snapshot, waits for the logs it covers to be purged, and
///    writes more logs
/// 3. Stops the node and clears its in-memory state (simulating restart)
/// 4. Builds the node again with `Raft::build()`, which recovers the state but runs no Raft task
/// 5. Before `run()`, verifies that the state machine holds both the snapshot data and the
///    re-applied tail: without the snapshot, the purged logs cannot rebuild the state
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn issue_881_transient_state_machine() -> anyhow::Result<()> {
    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        max_in_snapshot_log_to_keep: 0,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config.clone())?;
    // Enable save_committed to support transient state machines
    router.enable_saving_committed = true;

    tracing::info!("--- bring up single-node cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- write 10 logs");
    {
        let written = router.client_request_many(0, "foo", 10).await?;
        let last_log_id = written.last_log_id.expect("nonempty workload");
        log_index = last_log_id.index();
        router.wait(&0).applied_index(Some(log_index), "node-0 applied").await?;
    }

    let snapshot_log_id = log_id(1, 0, log_index);

    tracing::info!(
        log_index,
        "--- trigger snapshot and wait for the logs it covers to be purged"
    );
    {
        let n = router.get_raft_handle(&0)?;
        n.trigger().snapshot().await?;
        router.wait(&0).snapshot(snapshot_log_id, "snapshot created").await?;
        router.wait(&0).purged(Some(snapshot_log_id), "logs in snapshot purged").await?;
    }

    tracing::info!(log_index, "--- write 5 more logs after snapshot");
    {
        let written = router.client_request_many(0, "bar", 5).await?;
        let last_log_id = written.last_log_id.expect("nonempty workload");
        log_index = last_log_id.index();
        router.wait(&0).applied_index(Some(log_index), "node-0 applied new logs").await?;
    }

    let last_applied = log_id(1, 0, log_index);
    let membership = Some(AtLogPositionOf::<openraft_memstore::TypeConfig, _>::new(
        log_id(0, 0, 0),
        Membership::new_with_defaults(vec![btreeset! {0}], []),
    ));
    let client_status = hashmap! {
        "foo".to_string() => "request-9".to_string(),
        "bar".to_string() => "request-4".to_string(),
    };

    tracing::info!(log_index, "--- stop node-0 and clear its state machine");
    let (ls, sm) = {
        let Node {
            log_store: mut ls,
            state_machine: mut sm,
            ..
        } = router.stop_node(0).await?;

        tracing::info!(
            log_index,
            "--- only the snapshot keeps logs up to {}; the committed tail stays in the log",
            snapshot_log_id
        );
        {
            let log_state = ls.get_log_state().await?;
            assert_eq!(Some(snapshot_log_id), log_state.last_purged_log_id);

            let purged = ls.try_get_log_entries(..=snapshot_log_id.index()).await?;
            assert!(purged.is_empty(), "purged logs: {:?}", purged);

            let tail = ls.try_get_log_entries(snapshot_log_id.index() + 1..).await?;
            let tail_ids = tail.iter().map(|e| e.log_id).collect::<Vec<_>>();
            let want_ids = (snapshot_log_id.index() + 1..=log_index).map(|i| log_id(1, 0, i)).collect::<Vec<_>>();
            assert_eq!(want_ids, tail_ids);

            assert_eq!(Some(last_applied), ls.read_committed().await?);

            let snapshot = sm.get_current_snapshot().await?.expect("snapshot is persisted");
            assert_eq!(Some(snapshot_log_id), snapshot.meta.last_log_id().cloned());
        }

        tracing::info!(log_index, "--- state machine before clearing it");
        {
            let state = sm.get_state_machine().await;
            assert_eq!(Some(last_applied), state.last_applied_log_id());
            assert_eq!(membership, state.last_membership);
            assert_eq!(client_status, state.client_status);
        }

        // Clear state machine to simulate transient (in-memory) data loss.
        // The committed log id is preserved in log storage.
        sm.clear_state_machine().await;

        (ls, sm)
    };

    tracing::info!(
        log_index,
        "--- build node-0 again: it recovers the state but does not run yet"
    );
    let unstarted = Raft::build(0, Arc::new(config), router.clone(), ls, sm.clone()).await?;

    tracing::info!(
        log_index,
        "--- before run(), the state machine holds the snapshot data and the re-applied tail"
    );
    {
        let state = sm.get_state_machine().await;
        assert_eq!(Some(last_applied), state.last_applied_log_id());
        assert_eq!(membership, state.last_membership);
        assert_eq!(client_status, state.client_status);
    }

    tracing::info!(log_index, "--- run node-0: it applies the new term's blank log");
    let node = {
        let node = unstarted.run();
        log_index += 1;
        node.wait(timeout()).applied_index(Some(log_index), "node-0 applies after recovery").await?;
        node
    };

    node.shutdown().await?;
    Ok(())
}
