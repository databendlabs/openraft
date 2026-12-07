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

/// Applying writes wakes an already pending progress waiter at the expected log ID.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn apply_progress_api() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- verify initial applied progress with get()");
    let progress = {
        let n0 = router.get_raft_handle(&0)?;
        let progress = n0.watch_apply_progress();
        let got = progress.get();
        let want = Some(log_id(1, 0, log_index));
        assert_eq!(got, want);
        progress
    };

    let target_index = log_index + 5;
    tracing::info!(target_index, "--- register a pending apply waiter before writing");
    let waiter = {
        let target = Some(log_id(1, 0, target_index));
        let mut progress = progress.clone();
        let (started_tx, started_rx) = TypeConfig::oneshot();
        // A separate task keeps write completions from polling the waiter again.
        let waiter = TypeConfig::spawn(async move {
            let mut wait = pin!(progress.wait_until_ge(&target));
            let mut started_tx = Some(started_tx);
            poll_fn(|cx| {
                let polled = wait.as_mut().poll(cx);
                if let Some(started_tx) = started_tx.take() {
                    assert!(polled.is_pending(), "the target must not be applied before writing");
                    started_tx.send(()).expect("test is waiting for registration");
                }
                polled
            })
            .await
        });
        TypeConfig::timeout(WAIT_TIMEOUT, started_rx).await??;
        waiter
    };

    tracing::info!(target_index, "--- advance applied progress to wake the waiter");
    {
        let written = router.client_request_many(0, "foo", 5).await?;
        log_index += written.count;
    }

    tracing::info!(log_index, "--- compare both observations with the exact applied log ID");
    {
        let got_wait =
            TypeConfig::timeout(WAIT_TIMEOUT, waiter).await.context("pending apply waiter did not wake")???;
        let got_get = progress.get();
        let want = Some(log_id(1, 0, log_index));
        assert_eq!(got_wait, want);
        assert_eq!(got_get, want);
    }

    Ok(())
}
