use anyhow::Result;
use futures::FutureExt;
use openraft::Config;
use openraft::ServerState;
use openraft::errors::ClientWriteError;
use openraft::errors::ForwardReason;
use openraft::errors::ForwardToLeader;
use openraft::errors::RaftError;
use openraft::impls::ProgressResponder;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::IntoMemClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::Direction;
use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::long_lease;
use crate::fixtures::rpc_error_type::RpcErrorType;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_rule::RpcRule;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// Losing requests or just replies takes away the leader's write quorum until the link heals.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn client_write_retry_after_one_way_loss() -> Result<()> {
    let wait = timeout().unwrap();
    for lose_reply in [false, true] {
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..long_lease()
        };
        let mut router = RaftRouter::new(config)?;

        tracing::info!(
            lose_reply,
            "--- establish a leader and its write quorum on nodes 0, 1, and 2"
        );
        let committed = { router.new_cluster([0, 1, 2], []).await? };
        let leader = router.get_raft_handle(&0)?;
        let pending_index = committed + 1;

        tracing::info!(
            lose_reply,
            pending_index,
            "--- cut off node 2 and drop one direction of AppendEntries with node 1"
        );
        let (rule, mut pending) = {
            router.set_unreachable(2, true);
            let rule = if lose_reply {
                router
                    .set_rpc_post_hook(RpcKind::AppendEntries, |call| async move {
                        if call.from == 0 && call.to == 1 {
                            return Err(RpcErrorType::Unreachable.make_error(call.to, Direction::NetSend));
                        }
                        Ok(())
                    })
                    .await;
                None
            } else {
                let mut rule = RpcRule::new(0, 1, RpcKind::AppendEntries);
                rule.error = RpcErrorType::Unreachable;
                Some(router.add_rpc_rule(rule))
            };
            let (responder, pending) = ProgressResponder::complete_only();
            leader.client_write_ff(ClientRequest::make_request("pending", 1), Some(responder)).await?;
            leader
                .wait(timeout())
                .log_index(Some(pending_index), "the remaining lease permits one append")
                .await?;
            if lose_reply {
                router
                    .wait(&1)
                    .log_index(
                        Some(pending_index),
                        "the follower gets the entry before its reply is dropped",
                    )
                    .await?;
            }
            (rule, pending)
        };

        tracing::info!(
            lose_reply,
            pending_index,
            "--- after lease expiry a follower redirects, but the leader rejects without another append"
        );
        let request = ClientRequest::make_request("retry", 2);
        {
            router.wait_lease_expired([0]).await?;
            let direct = router.write(1, request.clone()).await.expect_err("follower must reject the write");
            let forward = direct.forward_to_leader().expect("follower knows the leader");
            assert_eq!(ForwardReason::NotLeader, forward.reason);
            assert_eq!(Some(0), forward.leader_id);

            let routed = TypeConfig::timeout(wait, router.write_following_leader(1, request.clone())).await?;
            let expected = ForwardToLeader::empty().with_reason(ForwardReason::LeaseExpired);
            assert_eq!(
                RaftError::APIError(ClientWriteError::ForwardToLeader(expected)),
                routed.expect_err("the old leader has no quorum")
            );

            let metrics =
                leader.wait(timeout()).state(ServerState::Leader, "lease expiry does not depose the leader").await?;
            assert_eq!(Some(pending_index), metrics.last_log_index);
            assert_eq!(Some(log_id(1, 0, committed)), metrics.local_committed);
            assert_eq!(Some(log_id(1, 0, committed)), metrics.last_applied);
            assert!(
                (&mut pending).now_or_never().is_none(),
                "the admitted write still awaits a quorum"
            );
            if !lose_reply {
                let metrics = router.wait(&1).state(ServerState::Follower, "the follower misses the request").await?;
                assert_eq!(Some(committed), metrics.last_log_index);
            }
        }

        tracing::info!(
            lose_reply,
            pending_index,
            "--- heal node 1 only, then retry on the same leader once its quorum returns"
        );
        let retried_index = pending_index + 1;
        {
            if let Some(rule) = rule {
                router.remove_rpc_rule(rule);
            } else {
                router.clear_rpc_post_hook(RpcKind::AppendEntries).await;
            }
            let refresh_started = TypeConfig::now();
            leader.trigger().heartbeat().await?;
            leader
                .wait(timeout())
                .leader_with_quorum_acked(Some(refresh_started), "node 1 renews the quorum lease")
                .await?;
            let admitted = TypeConfig::timeout(wait, pending).await???;
            assert_eq!(log_id(1, 0, pending_index), admitted.log_id);

            let retried = TypeConfig::timeout(wait, router.write(0, request)).await??;
            assert_eq!(log_id(1, 0, retried_index), retried.log_id);
            router.wait_applied_at_least([0, 1], retried_index, "both writes apply in order").await?;
        }

        tracing::info!(
            lose_reply,
            retried_index,
            "--- heal node 2 and require the whole cluster to catch up"
        );
        {
            router.set_unreachable(2, false);
            router.wait(&2).applied_index(Some(retried_index), "the isolated follower catches up").await?;
        }
    }
    Ok(())
}
