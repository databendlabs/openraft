use anyhow::Context;
use anyhow::Result;
use openraft::Config;
use openraft::SnapshotPolicy;

use crate::fixtures::RaftRouter;
use crate::fixtures::events::Events;
use crate::fixtures::log_id;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::ut_harness;

/// A learner switches from log replication to snapshot transfer when it falls behind a purge.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn snapshot_line_rate_to_snapshot() -> Result<()> {
    let snapshot_threshold: u64 = 10;

    let config = Config {
        snapshot_policy: SnapshotPolicy::LogsSinceLast(snapshot_threshold),
        max_in_snapshot_log_to_keep: 0,
        purge_batch_size: 1,
        enable_heartbeat: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let mut log_index = router.new_cluster([0], [1]).await?;

    tracing::info!(log_index, "--- catch the learner up with normal log replication");
    {
        router
            .client_request_many(0, "connected", (snapshot_threshold / 2 + 2 - log_index) as usize)
            .await?;
        log_index = snapshot_threshold / 2 + 2;

        router.wait(&1).applied_index(Some(log_index), "learner caught up by logs").await?;
    }

    let learner_next_index = log_index + 1;
    tracing::info!(learner_next_index, "--- isolate the learner and purge its missing logs");
    let snapshot_last = {
        router.set_network_error(1, true);

        router.client_request_many(0, "isolated", (snapshot_threshold - 1 - log_index) as usize).await?;
        log_index = snapshot_threshold - 1;

        let snapshot_last = log_id(1, 0, log_index);
        assert!(log_index > learner_next_index);
        router.wait(&0).snapshot(snapshot_last, "leader built snapshot").await?;
        router.wait(&0).purged(Some(snapshot_last), "leader purged logs needed by the learner").await?;
        snapshot_last
    };

    tracing::info!(log_index, "--- reconnect the learner and verify snapshot recovery");
    {
        let transfers = Events::default();
        let observed = transfers.clone();
        router
            .set_rpc_post_hook(RpcKind::InstallFullSnapshot, move |call| {
                if call.from == 0 && call.to == 1 {
                    let RpcRequest::InstallFullSnapshot(snapshot) = call.request else {
                        unreachable!("expected a full snapshot request");
                    };
                    observed.push(snapshot.meta.last_log_id().cloned());
                }
                futures::future::ready(Ok(()))
            })
            .await;
        router.set_network_error(1, false);

        router.wait(&1).applied_index(Some(log_index), "learner recovered its applied index").await?;
        router.wait(&1).snapshot(snapshot_last, "learner has a snapshot at the recovered index").await?;
        let received = transfers.wait(1).await.context("learner did not respond to a snapshot from the leader")?;
        assert_eq!(received[0], Some(snapshot_last));

        let (_, leader_sm) = router.get_storage_handle(&0)?;
        let (_, learner_sm) = router.get_storage_handle(&1)?;
        let leader = leader_sm.get_state_machine().await;
        let learner = learner_sm.get_state_machine().await;
        assert_eq!(
            learner.client_status, leader.client_status,
            "snapshot restored the leader's application state"
        );
    }

    Ok(())
}
