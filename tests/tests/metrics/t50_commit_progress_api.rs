use std::future::Future;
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

/// New commits wake an existing `wait_until_ge()` waiter and update `get()`.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn commit_progress_api() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- verify initial commit progress with get()");
    let progress = {
        let n0 = router.get_raft_handle(&0)?;
        let progress = n0.watch_commit_progress();
        assert_eq!(progress.get(), Some(log_id(1, 0, log_index)));
        progress
    };

    let target_index = log_index + 5;
    tracing::info!(target_index, "--- register the commit waiter before writing");
    let handle = {
        let (registered_tx, registered_rx) = TypeConfig::oneshot();
        let mut progress = progress.clone();
        // Poll in a separate task so the client writes cannot drive the waiter.
        let handle = TypeConfig::spawn(async move {
            let target = Some(log_id(1, 0, target_index));
            let mut wait = pin!(progress.wait_until_ge(&target));
            let mut registered_tx = Some(registered_tx);
            poll_fn(|cx| {
                let result = wait.as_mut().poll(cx);
                if let Some(tx) = registered_tx.take() {
                    assert!(result.is_pending(), "commit waiter must be pending before writing");
                    tx.send(()).expect("test is waiting for registration");
                }
                result
            })
            .await
        });
        TypeConfig::timeout(WAIT_TIMEOUT, registered_rx).await??;
        handle
    };

    tracing::info!(target_index, "--- send client requests to advance commit progress");
    {
        let written = router.client_request_many(0, "foo", 5).await?;
        log_index += written.count;
    }

    tracing::info!(log_index, "--- verify the waiter wakes at the committed log ID");
    {
        let got_wait = TypeConfig::timeout(WAIT_TIMEOUT, handle)
            .await
            .context("registered commit waiter did not finish")???;
        let want = Some(log_id(1, 0, log_index));
        assert_eq!(got_wait, want);
        assert_eq!(progress.get(), want);
    }

    Ok(())
}
