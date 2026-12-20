use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use openraft::Config;
use openraft::RaftMetrics;
use openraft::ServerState;
use openraft::Vote;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::RPCError;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::VoteRequest;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::events::Events;
use crate::fixtures::log_id;
use crate::fixtures::rpc_error_type::RpcErrorType;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_rule::RpcRule;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// With Pre-Vote enabled, an isolated follower does not inflate its term.
///
/// This is the scenario from databendlabs/openraft#1770: a follower that loses contact with the
/// leader keeps timing out. Without Pre-Vote it bumps its term every timeout (1 → 2 → 3 → ...),
/// and that inflated term disrupts the healthy leader once the follower reconnects. With Pre-Vote
/// the follower cannot reach a quorum to grant its Pre-Vote, so it never increments its term.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn pre_vote_prevents_term_inflation() -> Result<()> {
    let config = Config {
        enable_pre_vote: Some(true),
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- create cluster of 0,1,2; node 0 becomes leader at term 1");
    let (n0, n1, leader_term, follower_term) = {
        router.new_cluster([0, 1, 2], []).await?;
        let n0 = router.get_raft_handle(&0)?;
        let n1 = router.get_raft_handle(&1)?;
        let leader = n0.wait(timeout()).state(ServerState::Leader, "node 0 is leader").await?;
        let follower = n1.wait(timeout()).state(ServerState::Follower, "node 1 is follower").await?;
        (n0, n1, leader.current_term, follower.current_term)
    };

    tracing::info!(follower_term, "--- isolate node 1 and observe its automatic Pre-Vote");
    {
        router.set_network_error(1, true);
        let attempts = Events::default();
        let observed_attempts = attempts.clone();
        router
            .set_rpc_pre_hook(RpcKind::PreVote, move |call| {
                if call.from == 1 {
                    observed_attempts.push(call.to);
                }
                async { Ok(()) }
            })
            .await;
        attempts.wait(1).await.context("isolated node 1 must attempt a Pre-Vote")?;
    }

    tracing::info!(
        follower_term,
        leader_term,
        "--- terms stay stable across repeated election timeouts"
    );
    {
        TypeConfig::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            follower_term,
            n1.metrics().borrow_watched().current_term,
            "Pre-Vote must keep the isolated follower from bumping its term"
        );
        let leader = n0.wait(timeout()).state(ServerState::Leader, "node 0 still leader").await?;
        assert_eq!(leader_term, leader.current_term);
    }

    tracing::info!(leader_term, "--- reconnect node 1 and apply a new write from node 0");
    {
        router.set_network_error(1, false);
        let response = router.client_request(0, "after-reconnect", 1).await?;
        router
            .wait_applied_at_least([0, 1, 2], response.log_id.index(), "write applied after reconnect")
            .await?;
        let follower = n1.wait(timeout()).state(ServerState::Follower, "node 1 rejoins as follower").await?;
        assert_eq!(Some(0), follower.current_leader);
        assert_eq!(follower_term, follower.current_term);
        assert_eq!(leader_term, n0.metrics().borrow_watched().current_term);
    }

    Ok(())
}

/// Baseline contrast: with Pre-Vote disabled (the default), the same isolated follower *does*
/// inflate its term.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn without_pre_vote_term_inflates() -> Result<()> {
    let config = Config {
        enable_pre_vote: Some(false),
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- create cluster of 0,1,2");
    router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;
    n0.wait(timeout()).state(ServerState::Leader, "node 0 is leader").await?;
    n1.wait(timeout()).state(ServerState::Follower, "node 1 is follower").await?;

    let follower_term_before = n1.metrics().borrow_watched().current_term;

    tracing::info!("--- isolate node 1 and let many election timeouts pass");
    router.set_network_error(1, true);

    let inflated = |x: &RaftMetrics<TypeConfig>| x.current_term > follower_term_before;
    n1.wait(Some(Duration::from_secs(2)))
        .metrics(inflated, "without Pre-Vote the isolated follower inflates its term")
        .await?;

    Ok(())
}

/// A manual `trigger().elect(true)` is cautious: while the follower's own leader lease is valid,
/// `pre_elect` refuses to even start the Pre-Vote round, so the follower's term is left untouched
/// and the leader is not disrupted.
///
/// This is the administrative-safety scenario: an operator triggering an election on a node that
/// cannot currently win must not inflate the cluster term. Pre-Vote is requested per call here — it
/// does not depend on `Config::enable_pre_vote`, which is left at its default.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn manual_elect_with_pre_vote_does_not_disrupt_leader() -> Result<()> {
    let config = Config::default();

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- create cluster of 0,1,2; node 0 becomes leader");
    router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;
    n0.wait(timeout()).state(ServerState::Leader, "node 0 is leader").await?;
    n1.wait(timeout()).state(ServerState::Follower, "node 1 is follower").await?;

    let follower_term_before = n1.metrics().borrow_watched().current_term;
    let leader_term_before = n0.metrics().borrow_watched().current_term;

    tracing::info!("--- node 1 manually triggers a cautious (pre-vote) election");
    n1.trigger().elect(true).await?;

    tracing::info!("--- the round is refused locally; wait to observe no disruption");
    TypeConfig::sleep(Duration::from_millis(500)).await;

    tracing::info!("--- node 1's term is untouched and it stays a follower");
    assert_eq!(
        follower_term_before,
        n1.metrics().borrow_watched().current_term,
        "a declined Pre-Vote must not inflate the follower's term"
    );
    n1.wait(timeout()).state(ServerState::Follower, "node 1 stays follower").await?;

    tracing::info!("--- the leader kept leadership at the same term");
    n0.wait(timeout()).state(ServerState::Leader, "node 0 still leader").await?;
    assert_eq!(leader_term_before, n0.metrics().borrow_watched().current_term);

    Ok(())
}

/// Baseline contrast: a manual `trigger().elect(false)` starts a real election immediately and
/// inflates the follower's term, even against a healthy leader. This proves the previous test
/// exercises the Pre-Vote round rather than some other quiescence.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn manual_elect_without_pre_vote_inflates_term() -> Result<()> {
    let config = Config::default();

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- create cluster of 0,1,2; node 0 becomes leader");
    router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;
    n0.wait(timeout()).state(ServerState::Leader, "node 0 is leader").await?;
    n1.wait(timeout()).state(ServerState::Follower, "node 1 is follower").await?;

    let follower_term_before = n1.metrics().borrow_watched().current_term;

    tracing::info!("--- node 1 manually triggers a direct (no pre-vote) election");
    n1.trigger().elect(false).await?;

    tracing::info!("--- node 1's term inflates immediately");
    n1.wait(timeout())
        .metrics(
            |m| m.current_term > follower_term_before,
            "a direct manual election inflates the term",
        )
        .await?;

    Ok(())
}

/// With Pre-Vote enabled, a cluster must still elect a new leader after the current leader fails.
///
/// Pre-Vote makes elections *cautious*, not *impossible*: this is the core liveness requirement.
/// When the leader is isolated its lease expires on the remaining voters; they run a Pre-Vote
/// round, grant each other (no live leader holds a lease), and one wins and starts a real election.
/// If a node's in-flight Pre-Vote state were dropped before its peers' responses arrived, no voter
/// could ever assemble a Pre-Vote quorum and the cluster would stay leaderless forever.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn pre_vote_elects_new_leader_after_leader_isolated() -> Result<()> {
    let config = Config {
        enable_pre_vote: Some(true),
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- create cluster of 0,1,2; node 0 becomes leader");
    router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    n0.wait(timeout()).state(ServerState::Leader, "node 0 is leader").await?;

    tracing::info!("--- isolate the leader; nodes 1 and 2 still reach each other");
    router.set_network_error(0, true);

    tracing::info!("--- a new leader must emerge among 1,2 via the Pre-Vote path");
    for id in [1, 2] {
        router
            .wait_with_timeout(&id, Duration::from_secs(5))
            .metrics(
                |m| m.current_leader == Some(1) || m.current_leader == Some(2),
                "a new leader is elected via Pre-Vote after the old leader is isolated",
            )
            .await?;
    }

    Ok(())
}

/// A fully isolated voter whose peers are **unreachable** must not inflate its term, even when the
/// network implements `pre_vote`.
///
/// This guards the regression where an `Unreachable` Pre-Vote response was counted as a grant: an
/// isolated node would then synthesize a quorum of grants and run a real election anyway, defeating
/// Pre-Vote. The sibling [`pre_vote_prevents_term_inflation`] isolates with a `NetworkError`; this
/// one isolates with `Unreachable` specifically — the exact response a real network returns for a
/// partitioned peer, and the one previously (and wrongly) treated as a grant.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn pre_vote_unreachable_peer_is_not_a_grant() -> Result<()> {
    let config = Config {
        enable_pre_vote: Some(true),
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- create cluster of 0,1,2; node 0 becomes leader at term 1");
    router.new_cluster([0, 1, 2], []).await?;

    let n1 = router.get_raft_handle(&1)?;
    n1.wait(timeout()).state(ServerState::Follower, "node 1 is follower").await?;

    let follower_term_before = n1.metrics().borrow_watched().current_term;

    tracing::info!("--- isolate node 1 with Unreachable and let many election timeouts pass");
    router.set_unreachable(1, true);
    TypeConfig::sleep(Duration::from_secs(2)).await;

    tracing::info!("--- node 1's term must NOT inflate: an Unreachable peer is not a grant");
    assert_eq!(
        follower_term_before,
        n1.metrics().borrow_watched().current_term,
        "an Unreachable Pre-Vote response must not count toward the quorum"
    );

    Ok(())
}

/// A rejected Pre-Vote response with a higher vote must catch the requester up to that vote.
///
/// This is the minimal public reproduction for databendlabs/openraft#1796: node 1 cannot reach a
/// quorum because node 0 is isolated, and node 2 rejects node 1's Pre-Vote with a higher vote. If
/// node 1 ignores that higher vote, it keeps retrying from the stale term forever.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn pre_vote_rejection_with_higher_vote_catches_up_requester() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        enable_pre_vote: Some(true),
        ..Default::default()
    };

    let mut router = RaftRouter::new(config.clone())?;
    let log_index = router.new_cluster([0, 1, 2], []).await?;

    let n1 = router.get_raft_handle(&1)?;
    let n2 = router.get_raft_handle(&2)?;

    tracing::info!("--- isolate node 0 so node 1 cannot assemble a Pre-Vote quorum");
    router.set_network_error(0, true);
    tracing::info!(
        "let delayed heartbeats from node 0 arrive: one that arrived during node 1's Pre-Vote would reset `pre_candidate`, and node 1 would ignore node 2's response"
    );
    TypeConfig::sleep(Duration::from_millis(config.election_timeout_max * 2)).await;

    tracing::info!("--- move node 2 to a higher vote");
    let resp = n2
        .vote(VoteRequest {
            vote: Vote::new(10, 2),
            last_log_id: Some(log_id(1, 0, log_index)),
            leadership_transfer_from: Some(Vote::new_committed(1, 0)),
        })
        .await?;
    assert!(resp.vote_granted);
    router.wait(&2).vote(Vote::new(10, 2), "node 2 has a higher vote").await?;

    let rule = RpcRule::new(1, 2, RpcKind::Vote);
    let network_error_rule = router.add_rpc_rule(rule);
    let mut rule = RpcRule::new(1, 2, RpcKind::Vote);
    rule.error = RpcErrorType::Unreachable;
    let unreachable_rule = router.add_rpc_rule(rule);

    tracing::info!("--- node 1 sees node 2's higher vote through a rejected Pre-Vote response");
    n1.trigger().elect(true).await?;
    router
        .wait_with_timeout(&1, Duration::from_millis(1_000))
        .vote(Vote::new(10, 2), "node 1 catches up from a higher Pre-Vote rejection")
        .await?;

    tracing::info!("--- Vote faults leave PreVote deliverable and count the phases separately");
    {
        let counts = router.get_rpc_kind_count();
        let pre_votes = counts.get(&RpcKind::PreVote).copied().unwrap_or(0);
        let sent_pre_vote = pre_votes > 0;
        assert!(sent_pre_vote);
        let votes = counts.get(&RpcKind::Vote).copied().unwrap_or(0);
        assert_eq!(0, votes);
    }

    tracing::info!("--- fault rules apply in order and are removed individually");
    {
        let mut network = router.new_client(2, &()).await;
        let vote = Vote::new(11, 1);
        let last_log_id = log_id(1, 0, log_index);
        let request = VoteRequest::new(vote, Some(last_log_id));
        let option = RPCOption::new(Duration::from_secs(1));
        for (id, expected) in [
            (network_error_rule, RpcErrorType::NetworkError),
            (unreachable_rule, RpcErrorType::Unreachable),
        ] {
            let result = network.vote(request.clone(), option.clone()).await;
            let error = result.unwrap_err();
            let actual = match error {
                RPCError::Network(_) => RpcErrorType::NetworkError,
                RPCError::Unreachable(_) => RpcErrorType::Unreachable,
                other => panic!("unexpected RPC error: {other:?}"),
            };
            assert_eq!(expected, actual);
            router.remove_rpc_rule(id);
        }
    }

    tracing::info!("--- node 1 retries and wins with node 2's vote");
    n1.trigger().elect(true).await?;
    n1.wait(timeout()).state(ServerState::Leader, "node 1 becomes leader").await?;

    Ok(())
}

/// After missing a new leader's AppendEntries, a follower can still win Pre-Vote with another peer.
#[cfg(feature = "runtime-stats")]
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn pre_vote_survives_same_leader_committed_rejection() -> Result<()> {
    use openraft::errors::Fatal;
    use openraft::raft::VoteResponse;
    use openraft::stats::NotificationName;
    use openraft_memstore::OperationGate;

    use crate::fixtures::rpc_response::RpcResponse;

    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        election_timeout_min: 5_000,
        election_timeout_max: 6_000,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- create a three-voter cluster with node 0 leading term 1");
    let log_index = { router.new_cluster([0, 1, 2], []).await? };
    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;

    tracing::info!(log_index, "--- elect node 2 without replicating its term-2 blank entry");
    {
        for id in [0, 1] {
            router.add_rpc_rule(RpcRule::new(2, id, RpcKind::AppendEntries));
        }
        n0.trigger().transfer_leader(2).await?;
        router.wait(&2).vote(Vote::new_committed(2, 2), "node 2 wins term 2").await?;
        router.wait(&2).log_index(Some(log_index + 1), "node 2 appends its blank entry").await?;
        for id in [0, 1] {
            router.wait(&id).vote(Vote::new(2, 2), "voter has yet to learn node 2 won").await?;
        }
    }

    tracing::info!("--- let node 1 process node 2's rejection before delivering node 0's grant");
    {
        let grant = OperationGate::default();
        let responses = Events::default();
        let grant_gate = grant.clone();
        let observed_responses = responses.clone();
        router
            .set_rpc_post_hook(RpcKind::PreVote, move |call| {
                let gate = grant_gate.clone();
                let responses = observed_responses.clone();
                async move {
                    let RpcResponse::PreVote(response) = call.response else {
                        unreachable!("PreVote hook received {:?}", call.response);
                    };
                    responses.push((call.to, response));
                    if call.to == 0 {
                        gate.block().await;
                    }
                    Ok(())
                }
            })
            .await;

        let pre_vote_index = NotificationName::PreVoteResponse.index();
        let stats = n1.runtime_stats().await?;
        let before = stats.notification_counts[pre_vote_index];
        n1.trigger().elect(true).await?;

        let mut actual = responses.wait(2).await?;
        actual.sort_by_key(|(peer, _)| *peer);
        let grant_response = VoteResponse::new(Vote::new(2, 2), Some(log_id(1, 0, log_index)), true);
        let reject_response = VoteResponse::new(Vote::new_committed(2, 2), Some(log_id(2, 2, log_index + 1)), false);
        assert_eq!(vec![(0, grant_response), (2, reject_response)], actual);

        let rejection_processed = async {
            loop {
                let stats = n1.runtime_stats().await?;
                let received = stats.notification_counts[pre_vote_index];
                if received > before {
                    return Ok::<(), Fatal<TypeConfig>>(());
                }
                TypeConfig::yield_now().await;
            }
        };
        TypeConfig::timeout(Duration::from_secs(4), rejection_processed)
            .await
            .context("node 1 must process the rejection before receiving the grant")??;
        grant.release();
    }

    tracing::info!("--- node 1 uses node 0's grant to start and win term 3 in one attempt");
    {
        router.wait(&1).vote(Vote::new_committed(3, 1), "node 1 wins from the first Pre-Vote round").await?;
    }

    Ok(())
}
