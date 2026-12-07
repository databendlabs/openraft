use std::sync::mpsc::sync_channel;

use anyhow::Result;
use openraft::Config;
use openraft::SnapshotPolicy;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// A learner applies every acknowledged write exactly once and in log order.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn total_order_apply() -> Result<()> {
    const WRITES: usize = 64;

    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        snapshot_policy: SnapshotPolicy::Never,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- start leader 0 and observe applies on learner 1");
    let (bootstrap_index, applied) = {
        let bootstrap_index = router.new_cluster([0], [1]).await?;
        let (_store, sm) = router.get_storage_handle(&1)?;

        // Keep one extra slot so an unexpected apply cannot be hidden by a full channel.
        let (tx, rx) = sync_channel(WRITES + 1);
        sm.set_apply_observer(move |id| {
            let _ = tx.try_send(id);
        });
        (bootstrap_index, rx)
    };

    tracing::info!(bootstrap_index, writes = WRITES, "--- submit the writes to leader 0");
    let last_log_id = {
        let summary = router.client_request_many(0, "foo", WRITES).await?;
        let last_log_id = summary.last_log_id.expect("the workload acknowledges writes");
        assert_eq!(bootstrap_index + WRITES as u64, last_log_id.index());
        last_log_id
    };

    tracing::info!(%last_log_id, learner = 1, "--- propagate the final commit and check every apply");
    {
        router.get_raft_handle(&0)?.trigger().heartbeat().await?;
        router.wait(&1).metrics(|m| m.last_applied == Some(last_log_id), "final write applied").await?;

        let observed: Vec<_> = applied.try_iter().collect();
        let expected: Vec<_> = (bootstrap_index + 1..=last_log_id.index()).map(|index| log_id(1, 0, index)).collect();
        assert_eq!(expected, observed, "learner apply order");
    }

    Ok(())
}
