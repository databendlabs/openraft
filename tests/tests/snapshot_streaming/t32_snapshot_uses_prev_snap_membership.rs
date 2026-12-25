use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::Membership;
use openraft::RaftLogReader;
use openraft::SnapshotPolicy;
use openraft::StoredMembership;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftStateMachine;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// A second snapshot must preserve membership after the first snapshot purges its log entry.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn snapshot_uses_prev_snap_membership() -> Result<()> {
    let snapshot_threshold: u64 = 10;
    let max_keep = 3;

    let config = Config {
        snapshot_policy: SnapshotPolicy::LogsSinceLast(snapshot_threshold),
        max_in_snapshot_log_to_keep: max_keep,
        purge_batch_size: 1,
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let mut log_index = router.new_cluster([0, 1], []).await?;
    let membership_log_id = log_id(1, 0, log_index);
    let membership = StoredMembership::new(
        Some(membership_log_id),
        Membership::new_with_defaults(vec![btreeset! {0, 1}], []),
    );

    tracing::info!(log_index, "--- check the first snapshot after purge");
    {
        router.client_request_many(0, "0", (snapshot_threshold - 1 - log_index) as usize).await?;
        log_index = snapshot_threshold - 1;

        for id in [0, 1] {
            router.wait(&id).applied_index(Some(log_index), "send log to trigger snapshot").await?;
        }
        let snapshot_log_id = log_id(1, 0, log_index);
        let purged_index = log_index - max_keep;
        router.wait(&0).snapshot(snapshot_log_id, "1st snapshot").await?;
        router.wait(&0).purged(Some(log_id(1, 0, purged_index)), "purge after 1st snapshot").await?;

        let (mut store, mut sm) = router.get_storage_handle(&0)?;
        let logs = store.get_log_reader().await.try_get_log_entries(..).await?;
        let retained = logs.iter().map(|entry| entry.log_id).collect::<Vec<_>>();
        let expected = (purged_index + 1..=log_index).map(|index| log_id(1, 0, index)).collect::<Vec<_>>();
        assert_eq!(expected, retained, "retained log IDs after the first snapshot");
        assert!(!retained.contains(&membership_log_id), "membership log must be purged");

        let snapshot = sm.get_current_snapshot().await?.expect("first snapshot is stored");
        assert_eq!(Some(snapshot_log_id), snapshot.meta.last_log_id().cloned());
        assert_eq!(
            membership,
            snapshot.meta.stored_membership(),
            "first snapshot membership"
        );
    }

    tracing::info!(log_index, "--- check membership in the second snapshot");
    {
        router.client_request_many(0, "0", (snapshot_threshold * 2 - 1 - log_index) as usize).await?;
        log_index = snapshot_threshold * 2 - 1;

        for id in [0, 1] {
            router.wait(&id).applied_index(Some(log_index), "send log to trigger snapshot").await?;
        }
        let snapshot_log_id = log_id(1, 0, log_index);
        let purged_index = log_index - max_keep;
        router.wait(&0).snapshot(snapshot_log_id, "2nd snapshot").await?;
        router.wait(&0).purged(Some(log_id(1, 0, purged_index)), "purge after 2nd snapshot").await?;

        let (mut store, mut sm) = router.get_storage_handle(&0)?;
        let logs = store.get_log_reader().await.try_get_log_entries(..).await?;
        let retained = logs.iter().map(|entry| entry.log_id).collect::<Vec<_>>();
        let expected = (purged_index + 1..=log_index).map(|index| log_id(1, 0, index)).collect::<Vec<_>>();
        assert_eq!(expected, retained, "retained log IDs after the second snapshot");

        let snapshot = sm.get_current_snapshot().await?.expect("second snapshot is stored");
        assert_eq!(Some(snapshot_log_id), snapshot.meta.last_log_id().cloned());
        assert_eq!(
            membership,
            snapshot.meta.stored_membership(),
            "second snapshot membership"
        );
    }

    Ok(())
}
