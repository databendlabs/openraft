use std::sync::Mutex;

use anyhow::Result;
use openraft::Config;
use openraft::RaftLogReader;
use openraft::SnapshotPolicy;
use openraft::storage::RaftLogStorage;
use openraft::type_config::OneshotSender;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::ut_harness;

/// An in-flight append whose previous log ID is the purge boundary must not delay purge:
/// the request carries only retained entries, and the previous ID does not require a log read.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn replication_does_not_block_purge() -> Result<()> {
    let max_keep = 2;
    let config = Config {
        snapshot_policy: SnapshotPolicy::Never,
        max_in_snapshot_log_to_keep: max_keep,
        purge_batch_size: 1,
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initialize one voter and one learner");
    let mut log_index = router.new_cluster([0], [1]).await?;
    let leader = router.get_raft_handle(&0)?;

    tracing::info!(log_index, "--- replicate the prefix that the snapshot will purge");
    let purge_through = {
        let written = router.client_request_many(0, "0", 8).await?;
        log_index += written.count;
        leader.wait(Some(WAIT_TIMEOUT)).replication(1, Some(log_index), 0).await?;
        log_id(1, 0, log_index)
    };

    tracing::info!(%purge_through, "--- hold the first append carrying retained entries to the learner");
    let release_append = {
        let (entered, entered_rx) = TypeConfig::oneshot();
        let (release, release_rx) = TypeConfig::oneshot();
        let gate = Mutex::new(Some((entered, release_rx)));
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| {
                let hold = call.from == 0
                    && call.to == 1
                    && matches!(&call.request, RpcRequest::AppendEntries(append)
                        if append.prev_log_id == Some(purge_through) && !append.entries.is_empty());
                let gate = if hold { gate.lock().unwrap().take() } else { None };
                async move {
                    if let Some((entered, release)) = gate {
                        entered.send(()).ok();
                        release.await.ok();
                    }
                    Ok(())
                }
            })
            .await;

        let written = router.client_request_many(0, "0", max_keep as usize).await?;
        log_index += written.count;
        TypeConfig::timeout(WAIT_TIMEOUT, entered_rx).await??;
        release
    };

    tracing::info!(log_index, %purge_through, "--- snapshot and finish the purge without releasing the append");
    {
        leader.trigger().snapshot().await?;
        router.wait(&0).snapshot(log_id(1, 0, log_index), "leader built the snapshot").await?;
        router.wait(&0).purged(Some(purge_through), "leader purged while the append was held").await?;

        let (mut store, _) = router.get_storage_handle(&0)?;
        let mut reader = store.get_log_reader().await;
        let got: Vec<_> = reader.try_get_log_entries(..).await?.into_iter().map(|entry| entry.log_id).collect();
        let want: Vec<_> = (purge_through.index + 1..=log_index).map(|index| log_id(1, 0, index)).collect();
        assert_eq!(want, got, "a new reader sees only the retained suffix");
    }

    tracing::info!(
        log_index,
        "--- release the held append and let the learner apply the suffix"
    );
    {
        release_append.send(()).expect("the original append is still held");
        router.wait(&1).applied_index(Some(log_index), "learner applied the retained suffix").await?;
    }

    Ok(())
}
