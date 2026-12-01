use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::errors::RPCError;
use openraft::errors::Unreachable;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::ut_harness;

/// A chunk that fails with `Unreachable` ends a chunked snapshot transfer: the leader waits for
/// its backoff delay, then sends the snapshot again as a new transfer from the first chunk.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn chunked_snapshot_backs_off_after_unreachable() -> Result<()> {
    let backoff = Duration::from_millis(500);
    let config = Config {
        backoff: Some("500ms".to_string()),
        enable_heartbeat: false,
        max_in_snapshot_log_to_keep: 0,
        ..Default::default()
    }
    .validate()?;
    let mut router = RaftRouter::builder(config)?.chunked_snapshots().build();

    tracing::info!("--- bring up a single node cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(
        log_index,
        "--- snapshot node 0 and purge its logs, so a new learner needs the snapshot"
    );
    let snapshot_index = {
        log_index += router.client_request_many(0, "0", 5).await?.count;

        let n0 = router.get_raft_handle(&0)?;
        n0.trigger().snapshot().await?;
        router.wait(&0).snapshot(log_id(1, 0, log_index), "node 0 builds a snapshot").await?;
        n0.trigger().purge_log(log_index).await?;
        router.wait(&0).purged(Some(log_id(1, 0, log_index)), "node 0 purges its snapshot logs").await?;
        log_index
    };

    tracing::info!(
        log_index,
        "--- record every chunk sent to node 1, and fail the first one as unreachable"
    );
    let attempts = {
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let recorded = attempts.clone();
        router
            .set_rpc_pre_hook(RpcKind::InstallSnapshot, move |call| {
                let RpcRequest::InstallSnapshot(chunk) = &call.request else {
                    unreachable!("the hook is set only for chunks: {}", call.request);
                };
                let mut attempts = recorded.lock().unwrap();
                attempts.push((chunk.meta.snapshot_id.clone(), chunk.offset, TypeConfig::now()));
                let res = if attempts.len() == 1 {
                    let msg = format!("chunk lost: {}->{}", call.from, call.to);
                    Err(RPCError::Unreachable(Unreachable::<TypeConfig>::from_string(msg)))
                } else {
                    Ok(())
                };
                futures::future::ready(res)
            })
            .await;
        attempts
    };

    tracing::info!(
        log_index,
        "--- add learner 1, which installs the snapshot of the second transfer"
    );
    {
        router.new_raft_node(1).await?;
        router.add_learner(0, 1).await?;
        log_index += 1;

        router.wait(&1).snapshot(log_id(1, 0, snapshot_index), "node 1 installs the snapshot").await?;
        router.wait(&1).applied_index(Some(log_index), "node 1 applies the learner log").await?;
    }

    tracing::info!(
        log_index,
        "--- the second transfer starts from offset 0 after the backoff delay"
    );
    {
        let attempts = attempts.lock().unwrap().clone();
        assert_eq!(2, attempts.len(), "one failed and one successful chunk: {:?}", attempts);

        let (failed_id, failed_offset, failed_at) = &attempts[0];
        let (retried_id, retried_offset, retried_at) = &attempts[1];
        assert_eq!((0, 0), (*failed_offset, *retried_offset));
        assert_ne!(failed_id, retried_id, "the retry is a new transfer, not a resent chunk");

        let waited = *retried_at - *failed_at;
        assert!(
            waited >= backoff,
            "the retry waits for the backoff delay; waited: {:?}",
            waited
        );
    }

    Ok(())
}
