use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::ServerState;
use openraft::Vote;
use openraft::raft::VoteRequest;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftLogStorageExt;
use openraft::testing::blank_ent;
use openraft::testing::membership_ent;

use crate::fixtures::RaftRouter;
use crate::fixtures::ut_harness;

/// A voter rejects a longer log from an older term, and the candidate with
/// the shorter log from a newer term can win.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn elect_compare_last_log() -> Result<()> {
    let config = Config {
        enable_elect: false,
        enable_heartbeat: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    let (mut sto0, sm0) = router.new_store();
    let (mut sto1, sm1) = router.new_store();

    tracing::info!("--- fake store: sto0: last log: 2,1");
    {
        sto0.save_vote(&Vote::new(10, 0)).await?;

        sto0.blocking_append([
            //
            blank_ent::<openraft_memstore::TypeConfig>(0, 0, 0),
            membership_ent::<openraft_memstore::TypeConfig>(2, 0, 1, vec![btreeset! {0,1}]),
        ])
        .await?;
    }

    tracing::info!("--- fake store: sto1: last log: 1,2");
    let stale_last_log_id = {
        sto1.save_vote(&Vote::new(10, 0)).await?;

        let last_entry = blank_ent::<openraft_memstore::TypeConfig>(1, 0, 2);
        let last_log_id = last_entry.log_id;
        sto1.blocking_append([
            blank_ent::<openraft_memstore::TypeConfig>(0, 0, 0),
            membership_ent::<openraft_memstore::TypeConfig>(1, 0, 1, vec![btreeset! {0,1}]),
            last_entry,
        ])
        .await?;
        last_log_id
    };

    tracing::info!("--- bring up both voters without starting an election");
    {
        router.new_raft_node_with_sto(0, sto0, sm0).await?;
        router.new_raft_node_with_sto(1, sto1, sm1).await?;
    }

    let n0 = router.get_raft_handle(&0)?;
    tracing::info!(%stale_last_log_id, "--- node 0 rejects node 1's older log even in a higher election term");
    {
        let request = VoteRequest::new(Vote::new(11, 1), Some(stale_last_log_id));
        let response = n0.vote(request).await?;
        assert!(
            !response.vote_granted,
            "node 0 granted a vote to the stale log: {response}"
        );
    }

    tracing::info!("--- node 0 campaigns with its shorter, newer log and wins");
    {
        n0.trigger().elect(false).await?;
        router.wait(&0).state(ServerState::Leader, "node 0 wins with the newer log").await?;
    }

    Ok(())
}
