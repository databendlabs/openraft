use anyhow::Result;
use openraft::Config;
use openraft::ServerState;
use openraft::Vote;
use openraft::raft::VoteRequest;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::rpc_rule::RpcRule;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// A leader reverts to follower if a higher vote is seen when append-entries.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn append_sees_higher_vote() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        election_timeout_min: 500,
        election_timeout_max: 501,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    let log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;

    tracing::info!(
        log_index,
        "--- block heartbeats from node-0 to node-1, so that node-0 sees the higher vote only in the reply to the write's entries"
    );
    {
        let rule = RpcRule::new(0, 1, RpcKind::AppendEntries).matching(|request| {
            let RpcRequest::AppendEntries(request) = request else {
                return false;
            };
            request.entries.is_empty()
        });
        router.add_rpc_rule(rule);
    }

    router.set_unreachable(1, true);

    tracing::info!(log_index, "--- upgrade vote on node-1");
    {
        tracing::info!(log_index, "--- wait for node 0's lease to expire on node 1");
        router.wait_lease_expired([1]).await?;

        // Re-establish node-0's quorum lease through node-2 while node-1 remains isolated.
        let refresh_started = TypeConfig::now();
        n0.trigger().heartbeat().await?;
        n0.wait(timeout())
            .leader_with_quorum_acked(Some(refresh_started), "node-0 quorum lease recovered through node-2")
            .await?;

        router.set_unreachable(1, false);

        let node = router.get_raft_handle(&1)?;
        let resp = node
            .vote(VoteRequest {
                vote: Vote::new(10, 1),
                last_log_id: Some(log_id(10, 1, 5)),
                leadership_transfer_from: None,
            })
            .await?;

        assert!(resp.is_granted_to(&Vote::new(10, 1)));
    }

    // Current state:
    // n0: vote=(1,0)
    // n1: vote=(10,1)
    tracing::info!("--- a write operation will see a higher vote, then the leader revert to follower");
    {
        router.wait(&0).state(ServerState::Leader, "node-0 is leader").await?;

        TypeConfig::spawn(async move {
            let res = n0
                .client_write(ClientRequest {
                    client: "0".to_string(),
                    serial: 1,
                    status: "2".to_string(),
                })
                .await;

            tracing::debug!("--- client_write res: {:?}", res);
        });

        router.wait(&0).state(ServerState::Follower, "node-0 becomes follower due to a higher vote").await?;

        let vote = router.with_raft_state(0, |st| *st.vote_ref()).await?;
        assert_eq!(Vote::new(10, 1), vote, "higher vote is stored");
    }

    Ok(())
}
