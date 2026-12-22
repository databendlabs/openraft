use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::ServerState;

use crate::fixtures::RaftRouter;
use crate::fixtures::long_lease;
use crate::fixtures::ut_harness;

/// A removed voter may receive the removal entry, but not any subsequent writes.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn add_remove_voter() -> Result<()> {
    let c01234 = btreeset![0, 1, 2, 3, 4];
    let c0123 = btreeset![0, 1, 2, 3];

    let config = Config {
        enable_heartbeat: false,
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;

    let mut log_index = router.new_cluster(c01234.clone(), []).await?;

    tracing::info!(log_index, "--- write 100 logs");
    {
        router.client_request_many(0, "client", 100).await?;
        log_index += 100;

        router.wait_applied_at_least(c01234.iter().copied(), log_index, "write 100 logs").await?;
    }

    tracing::info!(log_index, "--- remove node 4");
    let removal_log_id = {
        let node = router.get_raft_handle(&0)?;
        let response = node.change_membership(c0123.clone(), false).await?;
        log_index = response.log_id.index;

        router
            .wait_applied_at_least(c0123.iter().copied(), log_index, "removed node 4 from membership")
            .await?;

        response.log_id
    };

    tracing::info!(%removal_log_id, "--- wait for the leader to drop node 4's replication target");
    {
        router
            .wait(&0)
            .metrics(
                |x| x.replication.as_ref().is_some_and(|targets| !targets.contains_key(&4)),
                "leader stopped replication to node 4",
            )
            .await?;
    }

    tracing::info!(log_index, "--- write another 100 logs");
    {
        router.client_request_many(0, "client", 100).await?;
        log_index += 100;

        for id in c0123.iter() {
            router.wait(id).applied_index(Some(log_index), "remaining voters apply new writes").await?;
        }
    }

    tracing::info!(%removal_log_id, "--- node 4 must not receive any entry past its removal");
    {
        let metrics = router
            .wait(&4)
            .metrics(
                |x| x.state == ServerState::Learner || x.state == ServerState::Candidate,
                "node 4 becomes a learner or starts an election, depending on whether it received the uniform config",
            )
            .await?;
        assert!(
            metrics.last_log_index <= Some(removal_log_id.index),
            "removed node 4 reached log index {:?}, past membership entry {removal_log_id}",
            metrics.last_log_index
        );
    }

    Ok(())
}
