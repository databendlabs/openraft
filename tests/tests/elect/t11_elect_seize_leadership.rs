use anyhow::Result;
use openraft::Config;
use openraft::ServerState;

use crate::fixtures::RaftRouter;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// A node with higher term takes leadership from the current leader.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn elect_seize_leadership() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- create cluster of 0,1,2");
    let log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    n0.wait(timeout()).state(ServerState::Leader, "node 0 becomes leader").await?;

    tracing::info!(
        log_index,
        "--- wait for the leases on nodes 0, the leader, 1 and 2 to expire"
    );
    router.wait_lease_expired([0, 1, 2]).await?;

    tracing::info!(log_index, "--- trigger election on node 1");
    {
        let n1 = router.get_raft_handle(&1)?;
        n1.trigger().elect(false).await?;

        n1.wait(timeout()).state(ServerState::Leader, "node 1 becomes leader").await?;
    }

    Ok(())
}
