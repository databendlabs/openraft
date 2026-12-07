use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use futures::StreamExt;
use openraft::Config;
use openraft::errors::RPCError;
use openraft::errors::Unreachable;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::ut_harness;

/// Append-entries should backoff when a `Unreachable` error is found.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn append_entries_backoff() -> Result<()> {
    let backoff = Duration::from_millis(500);
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        backoff: Some(format!("{0}ms ...{0}ms", backoff.as_millis())),
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initialize a 3-node cluster");
    router.new_cluster([0, 1, 2], []).await?;

    let (attempt_tx, mut attempt_rx) = futures::channel::mpsc::channel(2);

    tracing::info!("--- record and fail AppendEntries attempts to node 2");
    {
        let attempt_tx = Mutex::new(attempt_tx);
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| {
                let res = if call.to == 2 {
                    // Preserve the earliest attempts without delaying the injected failure.
                    let _ = attempt_tx.lock().unwrap().try_send(TypeConfig::now());
                    Err(RPCError::Unreachable(Unreachable::<TypeConfig>::from_string(
                        "unreachable",
                    )))
                } else {
                    Ok(())
                };
                futures::future::ready(res)
            })
            .await;
    }

    tracing::info!("--- verify nodes 0 and 1 can still serve and apply 10 writes");
    {
        let written = router.client_request_many(0, "0", 10).await?;
        let log_index = written.last_log_id.context("writes must return a final log ID")?.index();
        router.wait_applied_at_least([0, 1], log_index, "surviving quorum applies writes").await?;
    }

    tracing::info!(?backoff, "--- require a failed attempt and a delayed retry to node 2");
    {
        let first_failure = TypeConfig::timeout(WAIT_TIMEOUT, attempt_rx.next())
            .await
            .context("no AppendEntries attempt to node 2")?
            .context("attempt recorder closed")?;
        let retry = TypeConfig::timeout(WAIT_TIMEOUT, attempt_rx.next())
            .await
            .context("no AppendEntries retry to node 2")?
            .context("attempt recorder closed")?;
        let elapsed = retry - first_failure;
        assert!(
            elapsed >= backoff,
            "retried node 2 after {elapsed:?}, expected at least {backoff:?}"
        );
    }

    Ok(())
}
