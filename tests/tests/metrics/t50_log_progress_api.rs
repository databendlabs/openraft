use std::future::poll_fn;
use std::pin::pin;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use openraft::Config;
use openraft::Vote;
use openraft::raft::FlushPoint;
use openraft::type_config::OneshotSender;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// Test log progress API: get() and wait_until_ge()
///
/// What does this test do?
///
/// - Creates a single-node cluster
/// - Gets watch_log_progress() handle
/// - Verifies initial state with get()
/// - Registers a wait_until_ge() future for a concrete target
/// - Writes client requests to wake the registered waiter
/// - Verifies get() returns same value as wait_until_ge()
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn log_progress_api() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- get log progress watcher");
    let n0 = router.get_raft_handle(&0)?;
    let log_progress = n0.watch_log_progress();

    tracing::info!(log_index, "--- verify initial log progress with get()");
    let got = log_progress.get();
    let want = Some(FlushPoint::new(
        Vote::new_committed(1, 0),
        Some(log_id(1, 0, log_index)),
    ));
    assert_eq!(got, want);

    let target_index = log_index + 5;
    tracing::info!(target_index, "--- register the log progress waiter before writing");
    let handle = {
        let target = Some(FlushPoint::new(
            Vote::new_committed(1, 0),
            Some(log_id(1, 0, target_index)),
        ));
        let mut progress = n0.watch_log_progress();
        let (waiting_tx, waiting_rx) = TypeConfig::oneshot();
        let handle = TypeConfig::spawn(async move {
            let mut wait = pin!(progress.wait_until_ge(&target));
            let mut waiting_tx = Some(waiting_tx);
            // Return the first Pending after releasing the writer; don't poll again without a wake.
            poll_fn(|cx| {
                let status = wait.as_mut().poll(cx);
                if let Some(waiting_tx) = waiting_tx.take() {
                    assert!(status.is_pending(), "target has not been written yet");
                    waiting_tx.send(()).expect("test is waiting for registration");
                }
                status
            })
            .await
        });
        TypeConfig::timeout(WAIT_TIMEOUT, waiting_rx).await??;
        handle
    };

    tracing::info!(log_index, "--- send client requests to advance the flush frontier");
    {
        let written = router.client_request_many(0, "foo", 5).await?;
        log_index += written.count;
    }

    tracing::info!(
        log_index,
        "--- verify the registered waiter observes the exact flush frontier"
    );
    {
        let got_wait = TypeConfig::timeout(WAIT_TIMEOUT, handle)
            .await
            .context("registered log progress waiter did not complete")???;
        let got_get = log_progress.get();
        let want = Some(FlushPoint::new(
            Vote::new_committed(1, 0),
            Some(log_id(1, 0, log_index)),
        ));
        assert_eq!(got_wait, want);
        assert_eq!(got_get, want);
    }

    Ok(())
}

/// Test log progress API with leader change
///
/// What does this test do?
///
/// - Initializes a 3-node cluster with node 0 as leader
/// - Gets watch_log_progress() handle on node 1
/// - Spawns task to wait for log progress with term 2 (new leader)
/// - Shuts down node 0 to force re-election
/// - Triggers election on node 1 to become new leader
/// - Writes client requests on new leader
/// - Verifies wait_until_ge() returns with new leader's vote and log
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn log_progress_with_leader_change() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing 3-node cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    tracing::info!(log_index, "--- get log progress watcher on node 1");
    let n1 = router.get_raft_handle(&1)?;
    let log_progress = n1.watch_log_progress();

    tracing::info!(log_index, "--- verify initial log progress with get()");
    let got = log_progress.get();
    let want = Some(FlushPoint::new(
        Vote::new_committed(1, 0),
        Some(log_id(1, 0, log_index)),
    ));
    assert_eq!(got, want);

    tracing::info!(log_index, "--- spawn task to wait for log progress with term 2");
    let target_index = log_index + 4;
    let target = Some(FlushPoint::new(
        Vote::new_committed(2, 1),
        Some(log_id(2, 1, target_index)),
    ));

    let n0 = router.get_raft_handle(&0)?;
    n0.shutdown().await?;

    tracing::info!(log_index, "--- wait for node 0's lease to expire on nodes 1 and 2");
    router.wait_lease_expired([1, 2]).await?;

    let n1_clone = router.get_raft_handle(&1)?;
    let handle = TypeConfig::spawn(async move {
        let mut progress = n1_clone.watch_log_progress();
        progress.wait_until_ge(&target).await
    });

    tracing::info!(log_index, "--- shutdown node 0");
    router.stop_node(0).await?;

    tracing::info!(log_index, "--- trigger election on node 1");
    let n1 = router.get_raft_handle(&1)?;
    n1.trigger().elect(false).await?;

    tracing::info!(log_index, "--- send client requests to new leader");
    router
        .wait_with_timeout(&1, Duration::from_millis(2000))
        .leader_with_quorum_acked(None, "wait for node 1 to become leader and establish its leader lease")
        .await?;
    log_index += 1;
    let written = router.client_request_many(1, "foo", 3).await?;
    log_index += written.count;

    tracing::info!(log_index, "--- verify wait_until_ge returns with new leader's progress");
    let got_wait = handle.await??;
    let got_get = log_progress.get();

    let want = Some(FlushPoint::new(
        Vote::new_committed(2, 1),
        Some(log_id(2, 1, log_index)),
    ));
    assert_eq!(got_wait, want);
    assert_eq!(got_get, want);

    Ok(())
}

/// Test vote progress API: get() and wait_until_ge() with leader change
///
/// What does this test do?
///
/// - Initializes a 3-node cluster with node 0 as leader
/// - Gets a watch_vote_progress() handle on node 1
/// - Waits for at least node 1's candidate vote in term 2
/// - Triggers an election on node 1
/// - Verifies the watch may return the candidate vote or the committed vote
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn vote_progress_api() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        enable_heartbeat: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing 3-node cluster");
    let _log_index = router.new_cluster([0, 1, 2], []).await?;

    tracing::info!("--- get vote progress watcher on node 1");
    let n1 = router.get_raft_handle(&1)?;
    let vote_progress = n1.watch_vote_progress();

    tracing::info!("--- verify initial vote progress with get()");
    let got = vote_progress.get();
    let want = Some(Vote::new_committed(1, 0));
    assert_eq!(got, want);

    tracing::info!("--- shutdown node 0");
    {
        let n0 = router.get_raft_handle(&0)?;
        n0.shutdown().await?;

        tracing::info!("--- wait for node 0's lease to expire on nodes 1 and 2");
        router.wait_lease_expired([1, 2]).await?;
    }

    let candidate_vote = Some(Vote::new(2, 1));
    tracing::info!(node = 1, term = 2, "--- wait for at least the candidate vote");
    let handle = {
        let mut progress = vote_progress.clone();
        TypeConfig::spawn(async move { progress.wait_until_ge(&candidate_vote).await })
    };

    tracing::info!(node = 1, term = 2, "--- trigger election");
    {
        n1.trigger().elect(false).await?;
    }

    tracing::info!(node = 1, term = 2, "--- verify vote progress across both phases");
    {
        let got_wait = handle.await??;
        let got_get = vote_progress.get();
        let committed_vote = Some(Vote::new_committed(2, 1));
        assert!(
            got_wait == candidate_vote || got_wait == committed_vote,
            "expected the candidate or committed vote, got {got_wait:?}"
        );
        assert!(
            got_get == got_wait || got_get == committed_vote,
            "vote progress moved from {got_wait:?} to {got_get:?}"
        );
    }

    Ok(())
}
