use std::future::poll_fn;
use std::pin::pin;

use anyhow::Context;
use anyhow::Result;
use openraft::Config;
use openraft::type_config::OneshotSender;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// Test snapshot progress API: get() and wait_until_ge()
///
/// What does this test do?
///
/// - Creates a single-node cluster
/// - Gets `watch_snapshot_progress()` handle
/// - Verifies initial state with `get()`
/// - Registers a pending `wait_until_ge()` for a concrete target
/// - Triggers a snapshot to wake the already waiting consumer
/// - Verifies `get()` returns the same value as `wait_until_ge()`
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn snapshot_progress_api() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- get snapshot progress watcher");
    let n0 = router.get_raft_handle(&0)?;
    let progress = n0.watch_snapshot_progress();

    tracing::info!(log_index, "--- verify initial snapshot progress with get()");
    let got = progress.get();
    assert_eq!(got, None);

    tracing::info!(log_index, "--- write some logs");
    let written = router.client_request_many(0, "foo", 5).await?;
    log_index += written.count;

    let target = Some(log_id(1, 0, log_index));
    tracing::info!(log_index, "--- register a waiter before triggering the snapshot");
    let waiter = {
        let mut progress = progress.clone();
        let (registered_tx, registered_rx) = TypeConfig::oneshot();
        let waiter = TypeConfig::spawn(async move {
            let mut wait = pin!(progress.wait_until_ge(&target));
            let mut registered_tx = Some(registered_tx);
            poll_fn(|cx| {
                let status = wait.as_mut().poll(cx);
                if let Some(tx) = registered_tx.take() {
                    assert!(status.is_pending(), "the snapshot has not been triggered yet");
                    // Return Pending with the waiter's own waker so the trigger cannot repoll it.
                    tx.send(()).expect("test waits for registration");
                }
                status
            })
            .await
        });
        TypeConfig::timeout(WAIT_TIMEOUT, registered_rx)
            .await
            .context("snapshot waiter did not register")??;
        waiter
    };

    tracing::info!(log_index, "--- trigger the snapshot and verify it wakes the waiter");
    {
        n0.trigger().snapshot().await?;
        let got_wait = TypeConfig::timeout(WAIT_TIMEOUT, waiter)
            .await
            .context("snapshot progress did not wake the registered waiter")???;
        let got_get = progress.get();
        assert_eq!(got_wait, target);
        assert_eq!(got_get, target);
    }

    Ok(())
}
