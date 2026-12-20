use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::Vote;
use openraft::raft::VoteRequest;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// If a follower receives heartbeat, it should reject vote request until leader lease expired.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn heartbeat_reject_vote() -> Result<()> {
    let config = Config {
        heartbeat_interval: 200,
        election_timeout_min: 1000,
        election_timeout_max: 1001,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let now = TypeConfig::now();
    tracing::info!("let the clock move past `now`, so that a later vote renewal is after it");
    TypeConfig::sleep(Duration::from_millis(1)).await;

    let log_index = router.new_cluster([0, 1, 2], [3]).await?;

    let vote_modified_time = Arc::new(Mutex::new(Some(TypeConfig::now())));
    tracing::info!(log_index, "--- leader lease is set by heartbeat");
    {
        let m = vote_modified_time.clone();

        router
            .external_request(1, move |state| {
                let mut l = m.lock().unwrap();
                *l = state.vote_last_modified();
                assert!(state.vote_last_modified() > Some(now));
            })
            .await?;

        let now = TypeConfig::now();
        tracing::info!("let 700 ms pass, in which heartbeats renew node 1's vote");
        TypeConfig::sleep(Duration::from_millis(700)).await;

        let m = vote_modified_time.clone();

        router
            .external_request(1, move |state| {
                let l = m.lock().unwrap();
                assert!(state.vote_last_modified() > Some(now));
                assert!(state.vote_last_modified() > *l);
            })
            .await?;
    }

    let node0 = router.get_raft_handle(&0)?;
    let node1 = router.get_raft_handle(&1)?;

    tracing::info!(log_index, "--- leader lease rejects vote request");
    {
        let res = node1.vote(VoteRequest::new(Vote::new(10, 2), Some(log_id(10, 1, 10)))).await?;
        assert!(!res.is_granted_to(&Vote::new(10, 2)), "vote is rejected");
    }

    tracing::info!(log_index, "--- ensures no more blank-log heartbeat is used");
    {
        // TODO: this part can be removed when blank-log heartbeat is removed.
        TypeConfig::sleep(Duration::from_millis(1500)).await;
        router.wait(&1).applied_index(Some(log_index), "no log is written").await?;
    }

    tracing::info!(log_index, "--- disable heartbeat, vote request will be granted");
    {
        node0.runtime_config().heartbeat(false);
        tracing::info!("let 1500 ms pass without heartbeats, so that node 1's lease runs out");
        TypeConfig::sleep(Duration::from_millis(1500)).await;

        router.wait(&1).applied_index(Some(log_index), "no log is written").await?;

        let res = node1.vote(VoteRequest::new(Vote::new(10, 2), Some(log_id(10, 1, 10)))).await?;
        assert!(
            res.is_granted_to(&Vote::new(10, 2)),
            "vote is granted after leader lease expired"
        );
    }

    Ok(())
}
