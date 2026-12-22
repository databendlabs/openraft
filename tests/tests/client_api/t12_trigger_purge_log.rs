use openraft::Config;
use openraft::RaftLogReader;
use openraft::SnapshotPolicy;
use openraft::storage::RaftLogStorage;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::long_lease;
use crate::fixtures::ut_harness;

/// A manual purge past the snapshot removes only snapshotted logs.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn trigger_purge_log() -> anyhow::Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        // Disable building snapshot by policy.
        snapshot_policy: SnapshotPolicy::Never,
        // Disable auto purge by policy.
        max_in_snapshot_log_to_keep: u64::MAX,
        ..long_lease()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    tracing::info!(log_index, "--- write some logs");
    {
        let written = router.client_request_many(0, "0", 10).await?;
        let last_log_id = written.last_log_id.expect("nonempty workload");
        log_index = last_log_id.index();

        router.wait_applied_at_least([0, 1, 2], log_index, "write logs").await?;
    }

    let snapshot_log_id = log_id(1, 0, log_index);
    tracing::info!(%snapshot_log_id, "--- trigger snapshot for node 0");
    {
        let n0 = router.get_raft_handle(&0)?;
        n0.trigger().snapshot().await?;

        router.wait(&0).snapshot(snapshot_log_id, "node-0 snapshot").await?;
    }

    tracing::info!(log_index, "--- write another bunch of logs");
    {
        let written = router.client_request_many(0, "0", 10).await?;
        let last_log_id = written.last_log_id.expect("nonempty workload");
        log_index = last_log_id.index();

        router.wait_applied_at_least([0, 1, 2], log_index, "write logs").await?;
    }

    tracing::info!(log_index, %snapshot_log_id, "--- purge past the snapshot on node 0");
    {
        let n0 = router.get_raft_handle(&0)?;
        n0.trigger().purge_log(log_index).await?;
        router.wait(&0).purged(Some(snapshot_log_id), "purge stops at snapshot").await?;

        let (mut log_store, _) = router.get_storage_handle(&0)?;
        let log_state = log_store.get_log_state().await?;
        assert_eq!(Some(snapshot_log_id), log_state.last_purged_log_id);

        let mut reader = log_store.get_log_reader().await;
        let retained: Vec<_> = reader.try_get_log_entries(..).await?.into_iter().map(|entry| entry.log_id).collect();
        let expected: Vec<_> = (snapshot_log_id.index() + 1..=log_index).map(|index| log_id(1, 0, index)).collect();
        assert_eq!(expected, retained, "only the complete unsnapshotted suffix remains");
    }

    Ok(())
}
