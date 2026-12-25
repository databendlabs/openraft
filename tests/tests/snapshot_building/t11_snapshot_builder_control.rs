use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use openraft::Config;
use openraft::SnapshotPolicy;
use openraft::alias::SnapshotMetaOf;
use openraft::storage::RaftStateMachine;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::poll_until;
use crate::fixtures::ut_harness;

/// Test that state machine can refuse to build a snapshot.
///
/// What does this test do?
///
/// - Build a stable single node cluster and apply some logs.
/// - Have the state machine refuse snapshot building by returning None from
///   `try_create_snapshot_builder()`.
/// - Trigger snapshot building and verify no snapshot is created and state is unchanged.
/// - Have the state machine allow snapshot building again.
/// - Trigger snapshot building and verify it succeeds with state updated.
///
/// Note: `allow_build_snapshot()` is a test helper to control the state machine's behavior.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn sm_can_refuse_snapshot_building() -> Result<()> {
    let config = Config {
        snapshot_policy: SnapshotPolicy::Never,
        enable_heartbeat: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- send some logs");
    let written = router.client_request_many(0, "0", 9).await?;
    log_index += written.count;

    router.wait(&0).applied_index(Some(log_index), "write logs").await?;

    tracing::info!(
        log_index,
        "--- disable snapshot building via allow_build_snapshot(false)"
    );
    {
        let (_, sm) = router.get_storage_handle(&0)?;
        sm.allow_build_snapshot(false);
    }

    tracing::info!(
        log_index,
        "--- trigger snapshot with building disabled, should return None"
    );
    {
        let n0 = router.get_raft_handle(&0)?;
        let snapshot_progress = n0.watch_snapshot_progress();
        let (_, mut sm) = router.get_storage_handle(&0)?;
        let before = sm.try_create_snapshot_builder_count.load(Ordering::Relaxed);
        n0.trigger().snapshot().await?;

        // The worker handles the builder request before applying this write. Its refusal
        // notification also precedes the apply notification that advances RaftCore's metrics.
        router.client_request(0, "0", 9).await?;
        log_index += 1;
        router.wait(&0).applied_index(Some(log_index), "write after first refusal").await?;
        assert_eq!(
            before + 1,
            sm.try_create_snapshot_builder_count.load(Ordering::Relaxed),
            "the first disabled trigger should ask for a builder"
        );

        // Verify no snapshot was created in storage
        let snapshot = sm.get_current_snapshot().await?;
        assert!(
            snapshot.is_none(),
            "snapshot should not be created when building is disabled"
        );

        // Verify RaftState.snapshot_meta is unchanged
        let state = n0.with_raft_state(|st| st.clone()).await?;
        assert_eq!(
            SnapshotMetaOf::<TypeConfig>::default(),
            state.snapshot_meta,
            "snapshot_meta should remain default when building is disabled"
        );
        assert_eq!(None, snapshot_progress.get());
    }

    tracing::info!(
        log_index,
        "--- re-enable snapshot building via allow_build_snapshot(true)"
    );
    {
        let (_, sm) = router.get_storage_handle(&0)?;
        sm.allow_build_snapshot(true);
    }

    tracing::info!(log_index, "--- trigger snapshot with building enabled, should succeed");
    {
        let n0 = router.get_raft_handle(&0)?;
        let (_, sm) = router.get_storage_handle(&0)?;
        let before = sm.try_create_snapshot_builder_count.load(Ordering::Relaxed);
        n0.trigger().snapshot().await?;

        router.wait(&0).snapshot(log_id(1, 0, log_index), "snapshot created").await?;
        assert_eq!(
            before + 1,
            sm.try_create_snapshot_builder_count.load(Ordering::Relaxed),
            "the first snapshot should come from the enabled trigger"
        );
    }

    tracing::info!(log_index, "--- verify snapshot was created with correct state");
    let built_meta = {
        let n0 = router.get_raft_handle(&0)?;

        // Verify snapshot in storage
        let (_, mut sm) = router.get_storage_handle(&0)?;
        let snapshot = sm.get_current_snapshot().await?;
        assert!(snapshot.is_some(), "snapshot should be created");

        let snapshot = snapshot.unwrap();
        assert_eq!(
            snapshot.meta.last_log_id().cloned(),
            Some(log_id(1, 0, log_index)),
            "snapshot should contain all applied logs"
        );

        // Verify RaftState.snapshot_meta is updated
        let state = n0.with_raft_state(|st| st.clone()).await?;
        assert_eq!(
            Some(log_id(1, 0, log_index)),
            state.snapshot_meta.last_log_id().cloned(),
            "snapshot_meta should be updated"
        );
        assert_eq!(snapshot.meta.last_log_id().cloned(), n0.watch_snapshot_progress().get());
        snapshot.meta
    };

    tracing::info!(log_index, "--- disable again and verify another trigger is refused");
    {
        let (_, mut sm) = router.get_storage_handle(&0)?;
        sm.allow_build_snapshot(false);

        let n0 = router.get_raft_handle(&0)?;
        let snapshot_progress = n0.watch_snapshot_progress();
        let before = sm.try_create_snapshot_builder_count.load(Ordering::Relaxed);
        n0.trigger().snapshot().await?;

        let written = router.client_request_many(0, "0", 3).await?;
        log_index += written.count;
        router.wait(&0).applied_index(Some(log_index), "write after second refusal").await?;
        assert_eq!(
            before + 1,
            sm.try_create_snapshot_builder_count.load(Ordering::Relaxed),
            "the second disabled trigger should ask for a builder"
        );

        let snapshot = sm.get_current_snapshot().await?.context("old snapshot should still exist")?;
        assert_eq!(built_meta, snapshot.meta, "stored snapshot should remain unchanged");
        let meta = n0.with_raft_state(|st| st.snapshot_meta.clone()).await?;
        assert_eq!(built_meta, meta, "RaftState.snapshot_meta should remain unchanged");
        assert_eq!(built_meta.last_log_id().cloned(), snapshot_progress.get());
    }

    tracing::info!(log_index, "--- enable building again and snapshot the final logs");
    {
        let (_, mut sm) = router.get_storage_handle(&0)?;
        sm.allow_build_snapshot(true);

        let n0 = router.get_raft_handle(&0)?;
        let snapshot_progress = n0.watch_snapshot_progress();
        let before = sm.try_create_snapshot_builder_count.load(Ordering::Relaxed);
        n0.trigger().snapshot().await?;

        let last_log_id = log_id(1, 0, log_index);
        router.wait(&0).snapshot(last_log_id, "final snapshot").await?;
        assert_eq!(
            before + 1,
            sm.try_create_snapshot_builder_count.load(Ordering::Relaxed),
            "the final snapshot should come from the enabled trigger"
        );
        assert_eq!(Some(last_log_id), snapshot_progress.get());

        // Verify final snapshot in storage
        let snapshot = sm.get_current_snapshot().await?;
        assert_eq!(
            snapshot.unwrap().meta.last_log_id().cloned(),
            Some(log_id(1, 0, log_index)),
            "new snapshot should contain all logs"
        );

        // Verify final RaftState.snapshot_meta is updated
        let state = n0.with_raft_state(|st| st.clone()).await?;
        assert_eq!(
            Some(log_id(1, 0, log_index)),
            state.snapshot_meta.last_log_id().cloned(),
            "final snapshot_meta should be updated"
        );
    }

    Ok(())
}

/// Test that when state machine refuses snapshot building with LogsSinceLast policy,
/// OpenRaft waits for the next threshold before retrying.
///
/// What does this test do?
///
/// - Build a stable single node cluster with `SnapshotPolicy::LogsSinceLast(5)`.
/// - Apply some logs and have the state machine refuse snapshot building.
/// - Verify that OpenRaft doesn't repeatedly call `try_create_snapshot_builder()`.
/// - Apply more logs to reach the next threshold.
/// - Verify that OpenRaft retries after the threshold is reached.
/// - Allow snapshot building and verify it succeeds.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn sm_refuse_with_logs_since_last_policy() -> Result<()> {
    fn take_snapshot_builder_count(router: &RaftRouter, node: u64) -> Result<u64> {
        let (_, sm) = router.get_storage_handle(&node)?;
        Ok(sm.take_try_create_snapshot_builder_count())
    }

    let config = Config {
        snapshot_policy: SnapshotPolicy::LogsSinceLast(5),
        enable_heartbeat: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- disable snapshot building from the start");
    {
        let (_, sm) = router.get_storage_handle(&0)?;
        sm.allow_build_snapshot(false);
    }

    tracing::info!(
        log_index,
        "--- apply upto index=4 logs to trigger first snapshot attempt"
    );
    let written = router.client_request_many(0, "0", 4 - log_index as usize).await?;
    log_index += written.count;
    router.wait(&0).applied_index(Some(log_index), "applied upto index=4 logs").await?;

    tracing::info!(
        log_index,
        "--- applied upto index=4 logs; wait for the first snapshot attempt"
    );
    {
        let (_, sm) = router.get_storage_handle(&0)?;
        let asked = async || sm.try_create_snapshot_builder_count.load(Ordering::Relaxed) > 0;
        let what = "the state machine to be asked for a snapshot builder";
        poll_until(Duration::from_millis(1), Duration::from_secs(5), what, asked).await?;
    }

    let first_count = take_snapshot_builder_count(&router, 0)?;

    tracing::info!(first_count, "--- first attempt count (should be >= 1)");
    assert!(first_count >= 1, "expected at least one attempt, got {}", first_count);

    tracing::info!(log_index, "--- apply 3 more logs (not enough to reach threshold)");
    let written = router.client_request_many(0, "0", 3).await?;
    log_index += written.count;
    router.wait(&0).applied_index(Some(log_index), "applied 3 more logs").await?;

    // Reset counter after applying logs to isolate the idle period
    take_snapshot_builder_count(&router, 0)?;

    tracing::info!("stay idle for 300 ms, then write one log, which runs the routine actions");
    TypeConfig::sleep(Duration::from_millis(300)).await;
    let written = router.client_request_many(0, "0", 1).await?;
    log_index += written.count;
    router.wait(&0).applied_index(Some(log_index), "trigger check").await?;

    let second_count = take_snapshot_builder_count(&router, 0)?;

    tracing::info!(
        second_count,
        "--- second count after small write (should be 0, not retrying)"
    );
    assert_eq!(
        second_count, 0,
        "expected no retry before reaching threshold, got {}",
        second_count
    );

    tracing::info!(log_index, "--- apply 5 more logs to definitely reach threshold");
    let written = router.client_request_many(0, "0", 5).await?;
    log_index += written.count;
    router.wait(&0).applied_index(Some(log_index), "applied 5 more logs").await?;

    let third_count = take_snapshot_builder_count(&router, 0)?;
    tracing::info!(third_count, log_index, "third measurement");

    tracing::info!(
        third_count,
        log_index,
        "--- third count after reaching threshold (should be >= 1, retrying)"
    );
    assert!(
        third_count >= 1,
        "expected retry after reaching threshold, got {}",
        third_count
    );

    tracing::info!(log_index, "--- verify no snapshot was created");
    {
        let (_, mut sm) = router.get_storage_handle(&0)?;
        let snapshot = sm.get_current_snapshot().await?;
        assert!(
            snapshot.is_none(),
            "snapshot should not be created when building is disabled"
        );
    }

    Ok(())
}
