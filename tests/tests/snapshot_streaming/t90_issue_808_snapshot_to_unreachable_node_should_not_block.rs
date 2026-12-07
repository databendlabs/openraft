use std::sync::Mutex;

use anyhow::Context;
use anyhow::Result;
use openraft::Config;
use openraft::errors::Infallible;
use openraft::errors::RPCError;
use openraft::impls::ChangeMembers;
use openraft::type_config::OneshotSender;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::OperationGate;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::ut_harness;

/// A stalled snapshot to an unreachable learner must not block a voter change.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn snapshot_to_unreachable_node_should_not_block() -> Result<()> {
    let config = Config {
        purge_batch_size: 1,
        max_in_snapshot_log_to_keep: 0,
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        // Keep retries to the isolated learner frequent so it reaches snapshot replication
        // promptly after the purge.
        backoff: Some("10ms, 10ms".to_string()),
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0, 1], [2]).await?;

    tracing::info!(
        log_index,
        learner = 2,
        "--- isolate the learner and gate its snapshot RPC"
    );
    let (snapshot_gate, snapshot_completed) = {
        let snapshot_gate = OperationGate::default();
        let hook_gate = snapshot_gate.clone();
        // The first gated RPC owns the sender, so cancellation drops it without sending.
        let (completed_tx, completed_rx) = TypeConfig::oneshot();
        let completed_tx = Mutex::new(Some(completed_tx));
        router
            .set_rpc_pre_hook(RpcKind::InstallFullSnapshot, move |call| {
                let gate = hook_gate.clone();
                let to_learner = call.from == 0 && call.to == 2;
                let completed = if to_learner {
                    completed_tx.lock().unwrap().take()
                } else {
                    None
                };
                async move {
                    if to_learner {
                        gate.block().await;
                    }
                    if let Some(tx) = completed {
                        tx.send(()).ok();
                    }
                    Ok::<(), RPCError<TypeConfig, Infallible>>(())
                }
            })
            .await;
        router.set_network_error(2, true);
        (snapshot_gate, completed_rx)
    };

    let n = 10;
    tracing::info!(log_index, "--- write {} logs", n);
    {
        let written = router.client_request_many(0, "0", n).await?;
        log_index += written.count;
        router.wait(&0).applied_index(Some(log_index), format!("{} writes", n)).await?;
    }

    let n0 = router.get_raft_handle(&0)?;
    let snapshot_log_id = log_id(1, 0, log_index);

    tracing::info!(
        log_index,
        learner = 2,
        "--- purge the snapshot logs and wait for the learner's transfer to stall"
    );
    {
        n0.trigger().snapshot().await?;
        router.wait(&0).snapshot(snapshot_log_id, "snapshot").await?;
        router.wait(&0).purged(Some(snapshot_log_id), "logs in snapshot are purged").await?;
        TypeConfig::timeout(WAIT_TIMEOUT, snapshot_gate.entered())
            .await
            .context("snapshot RPC to node 2 never reached the gate")?;
    }

    tracing::info!(
        log_index,
        learner = 2,
        "--- commit the voter change and remove the learner while its snapshot RPC is held"
    );
    {
        // A voter-only edit keeps the learner's replication stream instead of closing it.
        let change = ChangeMembers::Batch(vec![
            ChangeMembers::ReplaceAllVoters([0].into()),
            ChangeMembers::RemoveNodes([2].into()),
        ]);
        let response = TypeConfig::timeout(WAIT_TIMEOUT, n0.change_membership(change, true))
            .await
            .context("the stalled snapshot blocked the membership change")??;
        log_index = response.log_id.index;
        router.wait(&0).voter_ids([0], "node 0 is the sole voter").await?;
    }

    tracing::info!(
        log_index,
        learner = 2,
        "--- verify the removed learner's snapshot RPC is canceled without releasing it"
    );
    {
        let completed = TypeConfig::timeout(WAIT_TIMEOUT, snapshot_completed)
            .await
            .context("the removed learner's snapshot RPC remained blocked at the gate")?;
        assert!(
            completed.is_err(),
            "the snapshot hook must be dropped without completing"
        );
        snapshot_gate.release();
    }

    tracing::info!(
        log_index,
        learner = 2,
        "--- reconnect and re-add the learner to restart snapshot replication"
    );
    {
        router.set_network_error(2, false);
        let response = TypeConfig::timeout(WAIT_TIMEOUT, n0.add_learner(2, (), false))
            .await
            .context("the sole voter did not commit the learner re-addition")??;
        log_index = response.log_id.index;
        router.wait(&2).snapshot(snapshot_log_id, "learner installs the snapshot on the new stream").await?;
        router.wait(&2).applied_index(Some(log_index), "learner catches up after being re-added").await?;
    }

    Ok(())
}
