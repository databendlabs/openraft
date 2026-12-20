use std::io;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::ServerState;
use openraft::SnapshotPolicy;
use openraft::StorageError;
use openraft::errors::Fatal;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::Unreachable;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::ut_harness;

#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn storage_error_stops_replication() -> Result<()> {
    let snapshot_threshold = 20;
    let live_log_index = snapshot_threshold + 11;

    let config = Config {
        snapshot_policy: SnapshotPolicy::LogsSinceLast(snapshot_threshold),
        max_in_snapshot_log_to_keep: 0,
        purge_batch_size: 1,
        enable_heartbeat: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- build a leader with a purged prefix and a live log suffix");
    let mut log_index = router.new_cluster([0], []).await?;
    router.client_request_many(0, "snapshot", (snapshot_threshold - 1 - log_index) as usize).await?;
    log_index = snapshot_threshold - 1;

    router.wait(&0).applied_index(Some(log_index), "snapshot trigger entries").await?;
    router.wait(&0).snapshot(log_id(1, 0, log_index), "leader has built snapshot").await?;
    router.wait(&0).purged(Some(log_id(1, 0, log_index)), "leader has purged snapshot logs").await?;

    router.client_request_many(0, "suffix", (live_log_index - log_index) as usize).await?;
    log_index = live_log_index;
    router.wait(&0).applied_index(Some(log_index), "leader has live suffix").await?;

    let sent_malformed = Arc::new(AtomicBool::new(false));
    {
        let sent_malformed = sent_malformed.clone();
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| {
                let malformed = match call.request {
                    RpcRequest::AppendEntries(append) if call.to == 1 => {
                        append.prev_log_id.is_none()
                            && append.entries.first().is_some_and(|entry| entry.log_id.index() > 0)
                    }
                    _ => false,
                };

                let res = if malformed {
                    sent_malformed.store(true, Ordering::SeqCst);
                    Err(RPCError::Unreachable(Unreachable::<TypeConfig>::from_string(
                        "malformed append-entries",
                    )))
                } else {
                    Ok(())
                };

                futures::future::ready(res)
            })
            .await;
    }

    let error = io::Error::other("injected limited_get_log_entries error");
    let source = TypeConfig::err_from_error(&error);
    let expected = Fatal::StorageError(StorageError::read_logs(source));

    tracing::info!("--- inject a read error on node 0 and register learner 1; registration may race shutdown");
    {
        router.new_raft_node(1).await?;
        router.set_fail_next_limited_get(&0, true)?;

        let leader = router.get_raft_handle(&0)?;
        match leader.add_learner(1, (), false).await {
            Ok(_) => {}
            Err(err) => assert_eq!(RaftError::Fatal(expected.clone()), err, "registering learner 1"),
        }
    }

    tracing::info!("--- node 0 must stop with the log read error from replication to learner 1");
    {
        let metrics = router.wait(&0).state(ServerState::Shutdown, "replication read error stops node 0").await?;
        assert_eq!(Err(expected), metrics.running_state);
    }

    tracing::info!("let 800 ms pass, in which a retried replication would send its request");
    TypeConfig::sleep(Duration::from_millis(800)).await;
    assert!(
        !sent_malformed.load(Ordering::SeqCst),
        "replication retried after a storage error and sent prev_log_id=None with entries after a purged prefix"
    );

    Ok(())
}
