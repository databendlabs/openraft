use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::EntryPayload;
use openraft::Membership;
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::NetworkError;
use openraft::errors::RPCError;
use openraft_memstore::TypeConfig;
use openraft_tests::fixtures::RaftRouter;
use openraft_tests::fixtures::WAIT_TIMEOUT;
use openraft_tests::fixtures::long_lease;
use openraft_tests::fixtures::rpc_kind::RpcKind;
use openraft_tests::fixtures::rpc_request::RpcRequest;
use openraft_tests::fixtures::ut_harness;

use super::promote_learners;
use crate::PromotionOutcome;
use crate::PromotionStage;

#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn resume_after_lost_add_reply_and_leader_change_during_catch_up() -> Result<()> {
    let config = Config {
        enable_elect: false,
        enable_tick: false,
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;
    let mut index = router.new_cluster([0, 1, 2], [4]).await?;
    router.new_raft_node(3).await?;
    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;
    let intent = BTreeMap::from([(3, Some(()))]);

    tracing::info!(
        index,
        "--- add learner 3 with its replication blocked and lose the reply"
    );
    {
        router.set_network_error(3, true);
        let report = promote_learners(&n0, &intent, WAIT_TIMEOUT).await;
        index += 1;
        assert!(
            matches!(report.outcome, PromotionOutcome::LearnerAdded { node_id: 3, log_id } if log_id.index() == index)
        );
        router.wait_applied_at_least([0, 1, 2], index, "learner 3 admitted").await?;
    }

    tracing::info!(
        index,
        "--- retry on node 0 and transfer leadership while it waits for learner 3"
    );
    {
        let last_ack = n0.metrics().borrow_watched().last_quorum_acked.as_deref().copied();
        let request = promote_learners(&n0, &intent, WAIT_TIMEOUT);
        let transfer = async {
            router
                .wait(&0)
                .metrics(
                    |m| m.last_quorum_acked.as_deref() > last_ack.as_ref(),
                    "retry has quorum contact",
                )
                .await?;
            n0.trigger().transfer_leader(1).await?;
            router.wait(&1).applied_index_at_least(Some(index + 1), "new leader commits its blank log").await?;
            anyhow::Ok(())
        };
        let (report, transferred) = tokio::join!(request, transfer);
        transferred?;
        assert!(matches!(report.outcome, PromotionOutcome::Pending {
            stage: PromotionStage::CatchUp,
            ..
        }));
        assert!(report.caught_up.is_empty());
        assert_eq!(index, report.membership.committed_log_id().unwrap().index());
    }

    tracing::info!(index, "--- another operator promotes node 4 before the retry on node 1");
    {
        router.wait(&1).replication(4, Some(index), 0).await?;
        n1.change_membership([0, 1, 2, 4], false).await?;
        router.set_network_error(3, false);
        let report = promote_learners(&n1, &BTreeMap::from([(3, None)]), WAIT_TIMEOUT).await;
        let PromotionOutcome::Committed { log_id, voters } = report.outcome else {
            panic!("expected committed uniform membership: {report:?}");
        };
        assert_eq!(BTreeSet::from([0, 1, 2, 3, 4]), voters);
        assert_eq!(BTreeSet::from([3]), report.caught_up);

        let reply_lost = promote_learners(&n1, &intent, WAIT_TIMEOUT).await;
        assert!(matches!(reply_lost.outcome, PromotionOutcome::Committed { log_id: seen, .. } if seen == log_id));
    }

    Ok(())
}

#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn resume_committed_joint_after_uniform_times_out() -> Result<()> {
    let mut router = RaftRouter::new(Config {
        enable_elect: false,
        ..long_lease()
    })?;
    let index = router.new_cluster([0, 1, 2], [3, 4]).await?;
    let n0 = router.get_raft_handle(&0)?;
    let n1 = router.get_raft_handle(&1)?;
    let intent = BTreeMap::from([(3, None), (4, None)]);

    tracing::info!(
        index,
        "--- commit the joint entry but block its uniform entry on node 0"
    );
    {
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| async move {
                if call.from == 0
                    && matches!(call.request, RpcRequest::AppendEntries(append)
                    if append.entries.iter().any(|e| e.log_id.index() == index + 2))
                {
                    return Err(RPCError::Network(NetworkError::<TypeConfig>::from_string(
                        "hold uniform config",
                    )));
                }
                Ok(())
            })
            .await;

        let report = promote_learners(&n0, &intent, Duration::from_secs(2)).await;
        assert!(matches!(report.outcome, PromotionOutcome::Unknown {
            stage: PromotionStage::Promote,
            ..
        }));
        let committed = report.membership.committed.unwrap();
        assert_eq!(index + 1, committed.log_id.index());
        assert_eq!(2, committed.payload.get_joint_config().len());
    }

    tracing::info!(index, "--- elect node 1 without the uncommitted uniform entry");
    {
        router.set_network_error(0, true);
        router.wait_lease_expired([1, 2, 3, 4]).await?;
        n1.trigger().elect(false).await?;
        router.wait(&1).state(ServerState::Leader, "node 1 wins under the joint config").await?;
        router.wait(&1).applied_index_at_least(Some(index + 2), "new leader commits its blank log").await?;
    }

    tracing::info!(
        index,
        "--- reconcile the joint configuration and commit one uniform entry"
    );
    {
        let report = promote_learners(&n1, &intent, WAIT_TIMEOUT).await;
        let PromotionOutcome::Committed { log_id, voters } = report.outcome else {
            panic!("expected committed uniform membership: {report:?}");
        };
        assert_eq!(index + 3, log_id.index());
        assert_eq!(BTreeSet::from([0, 1, 2, 3, 4]), voters);
    }

    Ok(())
}

#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn does_not_replace_an_unrelated_joint_configuration() -> Result<()> {
    let mut router = RaftRouter::new(Config {
        enable_elect: false,
        ..long_lease()
    })?;
    let index = router.new_cluster([0, 1, 2], [3, 4]).await?;
    let leader = router.get_raft_handle(&0)?;

    tracing::info!(
        index,
        "--- adopt another operator's joint change adding a different voter"
    );
    let joint = {
        let configs = vec![BTreeSet::from([0, 1, 2]), BTreeSet::from([0, 1, 2, 4])];
        let members = Membership::new(configs, BTreeMap::from([(0, ()), (1, ()), (2, ()), (3, ()), (4, ())]))?;
        leader.append_membership(members, EntryPayload::Blank, []).await?.log_id
    };

    tracing::info!(%joint, "--- learner 3's promotion leaves the unrelated joint entry alone");
    {
        let report = promote_learners(&leader, &BTreeMap::from([(3, None)]), WAIT_TIMEOUT).await;
        assert!(matches!(report.outcome, PromotionOutcome::Pending {
            stage: PromotionStage::Joint,
            ..
        }));
        assert_eq!(Some(&joint), report.membership.last_log_id());
        assert_eq!(Some(&joint), report.membership.committed_log_id());
    }

    Ok(())
}
