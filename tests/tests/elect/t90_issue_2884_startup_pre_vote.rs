use anyhow::Result;
use openraft::Config;
use openraft::ServerState;
use openraft::Vote;

use crate::fixtures::RaftRouter;
use crate::fixtures::events::Events;
use crate::fixtures::long_lease;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_rule::RpcRule;
use crate::fixtures::ut_harness;

/// With advanced leader IDs, even a rejected campaign for T3-N2 would fence out T3-N0.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_pre_vote_keeps_replacement_leader() -> Result<()> {
    let config = Config {
        enable_elect: false,
        enable_pre_vote: Some(true),
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;
    let index = router.new_cluster([0, 1, 2], []).await?;
    let n0 = router.get_raft_handle(&0)?;

    tracing::info!(index, "--- make node 2 leader in term 2, then stop it");
    let stopped = {
        n0.trigger().transfer_leader(2).await?;
        router.wait_applied_at_least([0, 1, 2], index + 1, "term 2 blank").await?;
        router.stop_node(2).await?
    };

    tracing::info!("--- elect node 0 in term 3 and keep its appends away from node 2");
    let blocked = {
        router.wait_lease_expired([0, 1]).await?;
        let blocked = router.add_rpc_rule(RpcRule::new(0, 2, RpcKind::AppendEntries));
        n0.trigger().elect(true).await?;
        router.wait_applied_at_least([0, 1], index + 2, "term 3 blank").await?;
        router.wait(&0).vote(Vote::new_committed(3, 0), "replacement leader").await?;
        blocked
    };

    tracing::info!("--- restart node 2 and let its startup campaign reach both voters first");
    {
        let replies = Events::default();
        let observed = replies.clone();
        router
            .set_rpc_post_hook(RpcKind::PreVote, move |call| {
                if call.from == 2 {
                    observed.push(call.to);
                }
                async { Ok(()) }
            })
            .await;
        router.new_raft_node_with_sto(2, stopped.log_store, stopped.state_machine).await?;
        replies.wait(2).await?;
        router.wait(&2).vote(Vote::new(3, 0), "adopt the pre-vote rejection").await?;
    }

    tracing::info!("--- node 2 follows node 0 and applies its next write without a new election");
    {
        router.remove_rpc_rule(blocked);
        let write = router.client_request(0, "after-restart", 1).await?;
        router.wait_applied_at_least([0, 1, 2], write.log_id.index(), "node 2 caught up").await?;
        router.wait(&2).current_leader(0, "node 2 follows node 0").await?;
        let leader = router.get_metrics(&0)?;
        assert_eq!(ServerState::Leader, leader.state);
        assert_eq!(Vote::new_committed(3, 0), leader.vote);
    }
    Ok(())
}
