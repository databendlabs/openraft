use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// Leader logs should be deleted up to snapshot.last_log_id-max_in_snapshot_log_to_keep after
/// building snapshot; Follower/learner should delete up to snapshot.last_log_id after installing
/// snapshot.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn purge_in_snapshot_logs() -> Result<()> {
    let max_keep = 2;

    let config = Config {
        max_in_snapshot_log_to_keep: max_keep,
        purge_batch_size: 1,
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;
    let mut log_index = router.new_cluster([0], [1]).await?;

    let leader = router.get_raft_handle(&0)?;
    let learner = router.get_raft_handle(&1)?;

    tracing::info!(log_index, "--- build snapshot on leader, check purged log");
    {
        let written = router.client_request_many(0, "0", 10).await?;
        log_index += written.count;
        leader.trigger().snapshot().await?;
        leader.wait(timeout()).snapshot(log_id(1, 0, log_index), "building 1st snapshot").await?;

        let purged_index = log_index - max_keep;
        let purged = log_id(1, 0, purged_index);
        leader.wait(timeout()).purged(Some(purged), "purged after 1st snapshot").await?;

        let (mut store, _) = router.get_storage_handle(&0)?;
        let mut reader = store.get_log_reader().await;
        let logs = reader.try_get_log_entries(..).await?;
        let mut got = Vec::new();
        for entry in &logs {
            got.push(entry.log_id);
        }

        let first = log_index + 1 - max_keep;
        let mut want = Vec::new();
        let mut index = first;
        while index <= log_index {
            want.push(log_id(1, 0, index));
            index += 1;
        }
        assert_eq!(want, got, "leader keeps max_in_snapshot_log_to_keep logs");
    }

    // Leader:  -------15..20
    // Learner: 0..10
    tracing::info!(log_index, "--- block replication, build another snapshot");
    {
        router.set_network_error(1, true);

        let written = router.client_request_many(0, "0", 5).await?;
        log_index += written.count;
        router.wait(&0).applied_index(Some(log_index), "write another 5 logs").await?;

        leader.trigger().snapshot().await?;
        leader.wait(timeout()).snapshot(log_id(1, 0, log_index), "building 2nd snapshot").await?;
    }

    tracing::info!(
        "let 2 s pass, in which replication to node 1 fails a request that read logs 10..15 just before the snapshot purged them"
    );
    TypeConfig::sleep(Duration::from_millis(2_000)).await;

    tracing::info!(
        log_index,
        "--- restore replication, install the 2nd snapshot on learner"
    );
    {
        router.set_network_error(1, false);

        learner.wait(timeout()).snapshot(log_id(1, 0, log_index), "learner install snapshot").await?;

        let (mut sto1, mut _sm) = router.get_storage_handle(&1)?;
        let logs = sto1.try_get_log_entries(..).await?;
        assert_eq!(0, logs.len());
    }

    tracing::info!(log_index, "--- check retained leader logs after the second purge");
    {
        let purged_index = log_index - max_keep;
        let purged = log_id(1, 0, purged_index);
        leader.wait(timeout()).purged(Some(purged), "purged after 2nd snapshot").await?;

        let (mut store, _) = router.get_storage_handle(&0)?;
        let mut reader = store.get_log_reader().await;
        let logs = reader.try_get_log_entries(..).await?;
        let mut got = Vec::new();
        for entry in &logs {
            got.push(entry.log_id);
        }

        let first = log_index + 1 - max_keep;
        let mut want = Vec::new();
        let mut index = first;
        while index <= log_index {
            want.push(log_id(1, 0, index));
            index += 1;
        }
        assert_eq!(want, got, "leader's local logs are purged");
    }

    Ok(())
}
