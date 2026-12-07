use std::sync::Mutex;

use anyhow::Context;
use anyhow::Result;
use openraft::Config;
use openraft::type_config::OneshotSender;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::IntoMemClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::ut_harness;

/// An empty `limited_get_log_entries` result sends a heartbeat instead of panicking.
///
/// Issue #1601: replication must still deliver the pending entry once reads recover.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn empty_limited_get_log_entries() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing 3-node cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    tracing::info!(log_index, "--- write some logs to establish replication");
    {
        let written = router.client_request_many(0, "foo", 5).await?;
        log_index += written.count;
        router.wait_applied_at_least([1, 2], log_index, "baseline applied").await?;
    }

    tracing::info!(
        log_index,
        "--- force empty reads and observe the append for the pending write"
    );
    {
        // Install a send hook after both followers applied the baseline, so its commit-only
        // append has already passed the hook point. Periodic heartbeats are disabled above.
        let (seen_tx, seen_rx) = TypeConfig::oneshot();
        let seen_tx = Mutex::new(Some(seen_tx));
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| {
                if call.from == 0
                    && call.to == 1
                    && let RpcRequest::AppendEntries(append) = &call.request
                    && append.entries.is_empty()
                    && append.prev_log_id.is_some_and(|id| id.index == log_index)
                    && let Some(tx) = seen_tx.lock().unwrap().take()
                {
                    let _ = tx.send(());
                }
                async { Ok(()) }
            })
            .await;

        router.set_return_empty_limited_get(&0, true)?;
        let raft = router.get_raft_handle(&0)?;
        raft.client_write_ff(ClientRequest::make_request("bar", 1), None).await?;
        log_index += 1;
        TypeConfig::timeout(WAIT_TIMEOUT, seen_rx)
            .await
            .context("no empty append for the pending write")??;
        raft.with_raft_state(|_| ()).await?;
    }

    tracing::info!(log_index, "--- restore reads and wait for the pending write to apply");
    {
        router.set_return_empty_limited_get(&0, false)?;
        router.clear_rpc_pre_hook(RpcKind::AppendEntries).await;
        router.wait(&1).applied_index(Some(log_index), "node 1 replicated").await?;
        router.wait(&2).applied_index(Some(log_index), "node 2 replicated").await?;
    }
    Ok(())
}
