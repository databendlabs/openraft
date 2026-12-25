use std::time::Duration;

use openraft::Config;
use openraft::ReadPolicy;
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::ClientWriteError;
use openraft::errors::ForwardReason;
use openraft::errors::LinearizableReadError;
use openraft::raft::TransferLeaderError;
use openraft::raft::TransferLeaderRequest;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::IntoMemClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::MemRaft;
use crate::fixtures::RaftRouter;
use crate::fixtures::events::Events;
use crate::fixtures::expect_timeout;
use crate::fixtures::long_lease;
use crate::fixtures::poll_until;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_response::RpcResponse;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// Test handling of transfer leader request.
///
/// Call [`handle_transfer_leader`](openraft::raft::Raft::handle_transfer_leader) on every
/// non-leader node to force establish a new leader.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn transfer_leader() -> anyhow::Result<()> {
    let config = Config {
        election_timeout_min: 150,
        election_timeout_max: 300,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let _log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;
    let n2 = router.get_raft_handle(&2)?;

    let metrics = n0.metrics().borrow_watched().clone();
    let leader_vote = metrics.vote;
    let last_log_id = metrics.last_applied;

    let req = TransferLeaderRequest::new(leader_vote, 2, last_log_id);

    tracing::info!("--- transfer Leader from 0 to 2");
    {
        n1.handle_transfer_leader(req.clone()).await??;
        n2.handle_transfer_leader(req.clone()).await??;

        n2.wait(timeout()).state(ServerState::Leader, "node-2 become leader").await?;
        n0.wait(timeout()).state(ServerState::Follower, "node-0 become follower").await?;
    }

    tracing::info!("--- cannot transfer Leader from 2 to 0 with an old vote");
    {
        let req = TransferLeaderRequest::new(leader_vote, 0, last_log_id);

        let actual_vote = n0
            .wait(timeout())
            .metrics(
                |m| m.vote.is_committed() && m.vote > leader_vote,
                "node-0 committed transferred leader vote",
            )
            .await?
            .vote;
        assert_eq!(
            Ok(Err(TransferLeaderError::VoteChanged {
                expected: leader_vote,
                actual: actual_vote,
            })),
            n0.handle_transfer_leader(req.clone()).await
        );
        n1.handle_transfer_leader(req.clone()).await??;

        let n0_res = n0
            .wait(Some(Duration::from_millis(1_000)))
            .state(ServerState::Leader, "node-0 cannot become leader with old leader vote")
            .await;

        expect_timeout(n0_res)?;
    }

    Ok(())
}

/// Test trigger transfer leader on the Leader.
///
/// Call [`trigger().transfer_leader()`](openraft::raft::trigger::Trigger::transfer_leader) on the
/// Leader node to force establish a new leader.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn trigger_transfer_leader() -> anyhow::Result<()> {
    let config = Config {
        election_timeout_min: 150,
        election_timeout_max: 300,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let _log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;
    let n2 = router.get_raft_handle(&2)?;

    tracing::info!("--- trigger transfer Leader from 0 to 2");
    {
        n0.trigger().transfer_leader(2).await?;

        n2.wait(timeout()).state(ServerState::Leader, "node-2 become leader").await?;
        n0.wait(timeout()).state(ServerState::Follower, "node-0 become follower").await?;
        n1.wait(timeout()).state(ServerState::Follower, "node-1 become follower").await?;
    }

    Ok(())
}

/// A leader keeps a transfer request in flight past its timeout, `election_timeout_min`, and
/// receives the response once the target answers.
///
/// Dropping the request at its timeout would cancel it, which resets the HTTP/2 stream of a
/// transport such as tonic. The router holds every transfer request for three timeouts before it
/// delivers it.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn transfer_leader_stays_in_flight_past_its_timeout() -> anyhow::Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        election_timeout_min: 100,
        election_timeout_max: 200,
        ..Default::default()
    };
    let hold = Duration::from_millis(3 * config.election_timeout_min);

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;

    tracing::info!(
        log_index,
        ?hold,
        "--- hold each transfer request past its timeout; record the responses the leader receives"
    );
    let responses = {
        router
            .set_rpc_pre_hook(RpcKind::TransferLeader, move |_call| async move {
                TypeConfig::sleep(hold).await;
                Ok(())
            })
            .await;

        let responses = Events::default();
        let observed = responses.clone();
        router
            .set_rpc_post_hook(RpcKind::TransferLeader, move |call| {
                let observed = observed.clone();
                async move {
                    let RpcResponse::TransferLeader(response) = call.response else {
                        unreachable!("TransferLeader hook received {:?}", call.response);
                    };
                    observed.push((call.to, response));
                    Ok(())
                }
            })
            .await;

        responses
    };

    tracing::info!(
        log_index,
        "--- transfer Leader to node 2; nodes 1 and 2 answer after the hold"
    );
    {
        n0.trigger().transfer_leader(2).await?;

        let mut actual = responses.wait(2).await?;
        actual.sort_by_key(|(target, _)| *target);
        assert_eq!(vec![(1, Ok(())), (2, Ok(()))], actual);
    }

    Ok(())
}

/// Reproduces an issue where, after `transfer_leader` is triggered on a leader,
/// repeated `ensure_linearizable(ReadIndex)` calls on that same node prevent the
/// cluster from electing a new leader.
///
/// Mechanism:
/// - `transfer_leader` sets `transfer_to` on the source and broadcasts `TransferLeaderRequest`.
///   Recipients disable their lease, but only the designated target calls `elect()` directly; other
///   voters must wait for their election timeout to fire.
/// - `ensure_linearizable(ReadIndex)` on the source emits `AppendEntries`, which bumps
///   `last_update` on every reachable follower regardless of lease state. Under sustained read
///   load, the follower's election timeout is perpetually postponed.
///
/// Setup:
/// - 3-voter cluster, n0 leader.
/// - n1 (the transfer target) is fully isolated, so `TransferLeaderRequest` never reaches it and it
///   cannot vote in any subsequent election.
/// - A background task drives `ensure_linearizable(ReadIndex)` on n0 in a tight loop, simulating an
///   application that keeps issuing reads during the transfer.
///
/// After the fix, reads on the source must respect `transfer_to` and return
/// `ForwardToLeader(target)`, which (a) pins the contract behaviorally and
/// (b) stops the read-driven `AppendEntries` so n2's lease/election timer
/// can fire.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn transfer_leader_with_dead_target_does_not_block_election() -> anyhow::Result<()> {
    let election_timeout_max = 300;

    let config = Config {
        // The only AE traffic should come from ReadIndex; otherwise heartbeat AE
        // would also bump follower last_update and the bug is no longer attributable
        // to ReadIndex specifically.
        enable_heartbeat: false,
        election_timeout_min: 150,
        election_timeout_max,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;
    router.network_send_delay(0);

    tracing::info!("--- initializing cluster");
    let _log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let n2 = router.get_raft_handle(&2)?;

    tracing::info!("--- isolate n1: it cannot receive TransferLeaderRequest or vote");
    router.set_network_error(1, true);

    tracing::info!("--- disable election on n0: it would campaign itself once the transfer expires");
    n0.runtime_config().elect(false);

    tracing::info!("--- background task: drive ReadIndex on n0 in a tight loop");
    let r = router.clone();
    TypeConfig::spawn(async move {
        loop {
            let _ = r.ensure_linearizable(0, ReadPolicy::ReadIndex).await;
            TypeConfig::sleep(Duration::from_millis(20)).await;
        }
    });

    tracing::info!("--- trigger transfer to n1");
    n0.trigger().transfer_leader(1).await?;

    tracing::info!("--- ensure_linearizable on n0 must return ForwardToLeader(1) after transfer");
    {
        // The transfer command is processed asynchronously by RaftCore; poll briefly.
        let redirected = async || forwards_to_transfer_target(&n0, ReadPolicy::ReadIndex).await;
        let what = "ForwardToLeader(1) for a ReadIndex read after the transfer";
        poll_until(Duration::from_millis(10), Duration::from_millis(500), what, redirected).await?;
    }

    tracing::info!("--- n2 must elect within 5 * election_timeout_max despite background reads");
    n2.wait(Some(Duration::from_millis(5 * election_timeout_max)))
        .state(ServerState::Leader, "n2 elects after n0 stops emitting read-index AE")
        .await?;

    Ok(())
}

/// `ensure_linearizable(LeaseRead)` on a transferring leader must redirect.
///
/// Mechanism is different from the `ReadIndex` case:
/// - `LeaseRead` short-circuits when `last_quorum_acked_time + leader_lease > now` and returns the
///   cached read without any quorum confirmation.
/// - `handle_transfer_leader` disables the *vote* lease but does not clear
///   `last_quorum_acked_time`. So pre-fix, the source keeps returning a successful `LeaseRead`
///   while a new leader may already be committing fresh entries -- the classic stale-read scenario.
///
/// After the fix, the read path checks `transfer_to` regardless of policy and returns
/// `ForwardToLeader(target)`.
///
/// The transfer target (n1) is isolated, mirroring the `ReadIndex` test. If it were
/// reachable it would elect immediately (the target calls `elect()` directly on
/// receiving `TransferLeaderRequest`), n0 would demote to follower, and the assertion
/// would pass for the wrong reason -- a follower's `forward_to_leader` always points
/// at the current leader independent of the transfer-gate behavior.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn transfer_leader_blocks_lease_read() -> anyhow::Result<()> {
    let config = Config {
        // Large lease so `last_quorum_acked + leader_lease` stays in the future for the
        // whole test. If the lease lapses, pre-fix `LeaseRead` returns
        // `ForwardToLeader::empty` for the wrong reason and masks the bug.
        heartbeat_interval: 1000,
        election_timeout_min: 1001,
        election_timeout_max: 1002,
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;
    router.network_send_delay(0);

    tracing::info!("--- initializing cluster");
    router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;

    // Ensure the initial leader log established a quorum lease before isolating n1.
    n0.wait(Some(Duration::from_millis(500)))
        .leader_with_quorum_acked(None, "leader has last_quorum_acked")
        .await?;

    // Sanity: LeaseRead succeeds before the transfer.
    n0.ensure_linearizable(ReadPolicy::LeaseRead).await.expect("LeaseRead succeeds on healthy leader");

    tracing::info!("--- isolate n1: it cannot receive TransferLeaderRequest or elect");
    router.set_network_error(1, true);

    tracing::info!("--- trigger transfer to n1");
    n0.trigger().transfer_leader(1).await?;

    tracing::info!("--- ensure_linearizable(LeaseRead) on n0 must return ForwardToLeader(1)");
    {
        let redirected = async || forwards_to_transfer_target(&n0, ReadPolicy::LeaseRead).await;
        let what = "a leadership-transfer ForwardToLeader(1) for a LeaseRead read after the transfer";
        poll_until(Duration::from_millis(10), Duration::from_millis(500), what, redirected).await?;
    }

    tracing::info!("--- a write on n0 must identify leadership transfer as the rejection reason");
    {
        let err = router
            .write(0, ClientRequest::make_request("transfer", 1))
            .await
            .expect_err("write must be rejected during leadership transfer");
        let ClientWriteError::ForwardToLeader(fwd) = err.into_api_error().expect("write returns an API error") else {
            panic!("expected ForwardToLeader");
        };
        assert_eq!(Some(1), fwd.leader_id);
        assert_eq!(ForwardReason::LeadershipTransfer, fwd.reason);
    }

    Ok(())
}

/// A leadership-transfer election succeeds while the other voters still hold a fresh leader
/// lease.
///
/// The `TransferLeaderRequest` is delivered only to the target: the other voters never receive
/// it, so their leases are never disabled. They grant the vote anyway, because the vote request
/// of a leadership-transfer election overrides the lease (Raft dissertation, section 4.2.3).
/// This is the deterministic form of a race where the target's vote request overtakes the
/// `TransferLeaderRequest` broadcast on its way to another voter.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn transfer_leader_overrides_lease() -> anyhow::Result<()> {
    let config = Config {
        // A lease far longer than the test: the voters' leases stay fresh throughout,
        // so a granted vote can only result from the leadership-transfer override.
        election_timeout_min: 10_000,
        election_timeout_max: 10_001,
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let n2 = router.get_raft_handle(&2)?;

    let metrics = n0.metrics().borrow_watched().clone();
    let leader_vote = metrics.vote;
    let last_log_id = metrics.last_applied;

    tracing::info!("--- transfer Leader from 0 to 2, deliver the request only to the target");
    {
        let req = TransferLeaderRequest::new(leader_vote, 2, last_log_id);
        n2.handle_transfer_leader(req).await??;

        n2.wait(timeout()).state(ServerState::Leader, "node-2 becomes leader within the lease").await?;
        n0.wait(timeout()).state(ServerState::Follower, "node-0 steps down").await?;
    }

    Ok(())
}

/// A transfer target may be a voter in the leader's effective membership while still
/// being a learner in its own effective membership if it has not replicated the
/// promotion entry yet.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn transfer_leader_to_promoted_learner_without_promotion_log_does_not_panic() -> anyhow::Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_tick: false,
        enable_elect: false,
        ..long_lease()
    };

    let mut router = RaftRouter::new(config)?;
    router.network_send_delay(0);

    tracing::info!("--- initialize 3 voters and node 3 as a learner");
    let mut log_index = router.new_cluster([0, 1, 2], [3]).await?;

    let n0 = router.get_raft_handle(&0)?;
    let n3 = router.get_raft_handle(&3)?;

    router
        .wait(&3)
        .metrics(
            |m| {
                m.state == ServerState::Learner
                    && !m.membership.last.as_ref().is_some_and(|entry| entry.payload.voter_ids().any(|id| id == 3))
                    && m.last_log_index == Some(log_index)
            },
            "node 3 starts as a caught-up learner",
        )
        .await?;

    tracing::info!("--- isolate node 3 before promoting it to voter");
    router.set_network_error(3, true);

    n0.change_membership([0, 1, 2, 3], false).await?;
    log_index += 1;

    router
        .wait(&0)
        .metrics(
            |m| {
                m.membership.last.as_ref().is_some_and(|entry| entry.payload.voter_ids().any(|id| id == 3))
                    && m.last_applied.as_ref().map(|log_id| log_id.index()) == Some(log_index)
            },
            "leader sees node 3 as a voter",
        )
        .await?;

    router
        .wait(&3)
        .metrics(
            |m| {
                !m.membership.last.as_ref().is_some_and(|entry| entry.payload.voter_ids().any(|id| id == 3))
                    && m.last_log_index < Some(log_index)
            },
            "node 3 has not received its promotion log",
        )
        .await?;

    let leader_metrics = n0.metrics().borrow_watched().clone();
    let expected_last_log_id = leader_metrics.last_applied;
    let actual_last_log_id = n3.data_metrics().borrow_watched().last_log;
    let req = TransferLeaderRequest::new(leader_metrics.vote, 3, expected_last_log_id);

    tracing::info!("--- deliver transfer directly to the stale target");
    let resp = n3.handle_transfer_leader(req).await;
    assert_eq!(
        Ok(Err(TransferLeaderError::LogNotFlushed {
            expected: expected_last_log_id,
            actual: actual_last_log_id,
        })),
        resp
    );

    tracing::info!("let 50 ms pass, in which a panic of node 3 would stop it");
    TypeConfig::sleep(Duration::from_millis(50)).await;

    let alive = n3.is_initialized().await;
    assert!(
        alive.is_ok(),
        "stale transfer target should ignore the transfer without panicking: {:?}",
        alive
    );

    Ok(())
}

/// The only voter recovers from a transfer to an unreachable learner and serves writes again.
///
/// The target cannot receive the transfer request. Node 0 steps down once the transfer has not
/// completed within an election timeout.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn only_voter_steps_down_after_transfer_to_unreachable_learner() -> anyhow::Result<()> {
    let config = Config {
        election_timeout_min: 150,
        election_timeout_max: 300,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config.clone())?;

    tracing::info!("--- bring up voter 0 and learner 1");
    let mut log_index = router.new_cluster([0], [1]).await?;

    let n0 = router.get_raft_handle(&0)?;
    let vote_before = n0.metrics().borrow_watched().vote;

    tracing::info!(
        log_index,
        "--- isolate learner 1, then node 0 transfers leadership to it and rejects writes"
    );
    {
        router.set_network_error(1, true);
        n0.trigger().transfer_leader(1).await?;

        let err = n0
            .client_write(ClientRequest::make_request("transfer", 1))
            .await
            .expect_err("write must be rejected during leadership transfer");
        let ClientWriteError::ForwardToLeader(fwd) = err.into_api_error().expect("write returns an API error") else {
            panic!("expected ForwardToLeader");
        };
        assert_eq!(Some(1), fwd.leader_id);
        assert_eq!(ForwardReason::LeadershipTransfer, fwd.reason);
    }

    tracing::info!(
        log_index,
        "--- node 0 steps down after an election timeout and leads a new term"
    );
    {
        n0.wait(Some(Duration::from_millis(5 * config.election_timeout_max)))
            .metrics(
                |m| m.state == ServerState::Leader && m.vote.is_committed() && m.vote > vote_before,
                "node 0 leads a new term",
            )
            .await?;

        log_index += 1;
        n0.wait(timeout())
            .applied_index(Some(log_index), "node 0 applies the blank entry of its new term")
            .await?;
    }

    tracing::info!(log_index, "--- node 0 commits a write in the new term");
    {
        let resp = n0.client_write(ClientRequest::make_request("after-transfer", 1)).await?;
        log_index += 1;

        assert_eq!(log_index, resp.log_id.index());
    }

    Ok(())
}

/// A leader steps down after a failed transfer when no other voter campaigns, wins a new term, and
/// serves writes again.
///
/// Elections are disabled on nodes 1 and 2, and the transfer target, node 3, does not exist. So
/// only node 0 can end the transfer.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn leader_steps_down_after_transfer_when_no_other_voter_campaigns() -> anyhow::Result<()> {
    let config = Config {
        election_timeout_min: 150,
        election_timeout_max: 300,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config.clone())?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let vote_before = n0.metrics().borrow_watched().vote;

    tracing::info!(
        log_index,
        "--- disable election on nodes 1 and 2, then transfer to node 3"
    );
    {
        for id in [1, 2] {
            router.get_raft_handle(&id)?.runtime_config().elect(false);
        }

        n0.trigger().transfer_leader(3).await?;
    }

    tracing::info!(
        log_index,
        "--- node 0 steps down after an election timeout and leads a new term"
    );
    {
        n0.wait(Some(Duration::from_millis(5 * config.election_timeout_max)))
            .metrics(
                |m| m.state == ServerState::Leader && m.vote.is_committed() && m.vote > vote_before,
                "node 0 leads a new term",
            )
            .await?;

        log_index += 1;
        n0.wait(timeout())
            .applied_index(Some(log_index), "node 0 applies the blank entry of its new term")
            .await?;
    }

    tracing::info!(log_index, "--- node 0 commits a write in the new term");
    {
        let resp = n0.client_write(ClientRequest::make_request("after-transfer", 1)).await?;
        log_index += 1;

        assert_eq!(log_index, resp.log_id.index());
    }

    Ok(())
}

/// Whether a read on `n0` under `policy` fails with `ForwardToLeader(1)`, giving the leadership
/// transfer to node 1 as its reason.
async fn forwards_to_transfer_target(n0: &MemRaft, policy: ReadPolicy) -> bool {
    let res = n0.ensure_linearizable(policy).await;
    if let Err(e) = &res
        && let Some(LinearizableReadError::ForwardToLeader(fwd)) = e.api_error()
    {
        return fwd.leader_id == Some(1) && fwd.reason == ForwardReason::LeadershipTransfer;
    }
    false
}
