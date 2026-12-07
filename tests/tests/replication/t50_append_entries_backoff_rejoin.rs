use anyhow::Result;
use openraft::Config;

use crate::fixtures::Node;
use crate::fixtures::RaftRouter;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// A restarted unreachable node should recover correctly, and catch up with the leader:
/// - Setup cluster {0,1,2}, Shutdown leader node-0;
/// - Elect node-1, write some logs;
/// - Restart node-0, it should receive append-entries from node-1 and catch up.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn append_entries_backoff_rejoin() -> Result<()> {
    let config = Config {
        election_timeout_min: 100,
        election_timeout_max: 200,
        enable_elect: false,
        // Disable heartbeat to make the problem clear.
        enable_heartbeat: true,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let log_index = router.new_cluster([0, 1, 2], []).await?;

    let client = "1";
    let n = 10;

    tracing::info!(log_index, "--- set node 0 to unreachable and remove it");
    router.set_unreachable(0, true);

    let Node {
        log_store: ls0,
        state_machine: sm0,
        ..
    } = router.stop_node(0).await?;
    let n1 = router.get_raft_handle(&1)?;

    tracing::info!(log_index, "--- elect node-1");
    {
        tracing::info!(
            log_index,
            "--- wait for node 0's lease to expire on nodes 1 and 2, or node 2 rejects the vote"
        );
        router.wait_lease_expired([1, 2]).await?;

        n1.trigger().elect(false).await?;
        n1.wait(timeout())
            .leader_with_quorum_acked(None, "node-1 elects and establishes its leader lease")
            .await?;
    }

    tracing::info!(log_index, "--- write {n} entries to node-1");
    let last_log_id = {
        let written = router.client_request_many(1, client, n).await?;
        let last_log_id = written.last_log_id.expect("nonempty workload");
        n1.wait(timeout())
            .applied_index_at_least(Some(last_log_id.index()), format!("node-1 applies {n} writes"))
            .await?;
        last_log_id
    };

    tracing::info!(%last_log_id, "--- restart node-0 and verify it applies the final write");
    {
        router.new_raft_node_with_sto(0, ls0, sm0).await?;
        router.set_unreachable(0, false);

        router
            .wait(&0)
            .metrics(
                |m| m.last_applied == Some(last_log_id),
                format!("node-0 applies final write {last_log_id}"),
            )
            .await?;

        let (_, sm) = router.get_storage_handle(&0)?;
        let state = sm.get_state_machine().await;
        let expected = format!("request-{}", n - 1);
        assert_eq!(
            Some(&expected),
            state.client_status.get(client),
            "node-0 final client value"
        );
    }

    Ok(())
}
