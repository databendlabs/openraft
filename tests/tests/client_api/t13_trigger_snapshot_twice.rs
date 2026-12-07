use std::time::Duration;

use anyhow::Context;
use openraft::Config;
use openraft::SnapshotPolicy;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::BlockOperation;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// RaftCore must keep serving writes after two snapshots complete at the same applied log ID.
///
/// Before the release-0.9 fix (253c31c1), the second completion tried to advance the snapshot
/// log ID unconditionally and tripped a debug assertion.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn trigger_snapshot_twice_at_same_last_applied() -> anyhow::Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_tick: false,
        enable_elect: false,
        snapshot_policy: SnapshotPolicy::Never,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing single-node cluster");
    let log_index = router.new_cluster([0], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let snap_at = log_id(1, 0, log_index);

    tracing::info!(log_index, "--- first trigger().snapshot(): build at {}", snap_at);
    {
        n0.trigger().snapshot().await?;
        router.wait(&0).snapshot(snap_at, "first snapshot built").await?;
    }

    tracing::info!(
        log_index,
        "--- hold the second build after it captures the same applied log id"
    );
    let next_build = {
        let (_, sm) = router.get_storage_handle(&0)?;
        let duplicate = sm.block.pause(BlockOperation::PublishSnapshot);
        n0.trigger().snapshot().await?;
        TypeConfig::timeout(timeout().unwrap(), duplicate.entered())
            .await
            .context("duplicate snapshot reached publication")?;

        let next_build = sm.block.pause(BlockOperation::DelayBuildingSnapshot);
        duplicate.release();
        next_build
    };

    tracing::info!(
        log_index,
        "--- wait for RaftCore to accept a new build after the duplicate"
    );
    {
        // The snapshot metric is unchanged. Requests made while the duplicate is still
        // outstanding are ignored; the next builder can enter only after RaftCore has
        // handled the duplicate completion and cleared its build flag.
        TypeConfig::timeout(timeout().unwrap(), async {
            loop {
                n0.trigger().snapshot().await?;
                if TypeConfig::timeout(Duration::from_millis(10), next_build.entered()).await.is_ok() {
                    return anyhow::Ok(());
                }
            }
        })
        .await
        .context("RaftCore handled the duplicate snapshot and admitted another build")??;
    }

    tracing::info!(
        log_index,
        "--- confirm the node applies a write after the duplicate completion"
    );
    {
        router.client_request_many(0, "after_dup_snap", 1).await?;
        let log_index = log_index + 1;
        router.wait(&0).applied_index(Some(log_index), "raft core survived duplicate snapshot").await?;
        next_build.release();
    }

    Ok(())
}
