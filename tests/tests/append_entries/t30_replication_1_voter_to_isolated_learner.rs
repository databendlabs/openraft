use anyhow::Result;
use openraft::Config;

use crate::fixtures::RaftRouter;
use crate::fixtures::ut_harness;

/// An isolated learner does not block voter writes and catches up after reconnecting.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn replication_1_voter_to_isolated_learner() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let mut log_index = router.new_cluster([0], [1]).await?;

    tracing::info!(log_index, "--- verify node 0 can write while learner 1 is isolated");
    {
        router.set_network_error(1, true);

        router.client_request_many(0, "0", (10 - log_index) as usize).await?;
        log_index = 10;

        router.wait(&0).applied_index(Some(log_index), "writes applied during isolation").await?;
    }

    tracing::info!(log_index, "--- reconnect learner 1 and verify it applies a new write");
    {
        router.set_network_error(1, false);

        let log_id = router.client_request(0, "reconnected", 0).await?.log_id;
        router
            .wait(&1)
            .metrics(
                |m| m.last_applied == Some(log_id),
                format!("learner applies {log_id} after reconnection"),
            )
            .await?;
    }
    Ok(())
}
