use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::LogIdOptionExt;
use openraft::Membership;
use openraft::alias::AtLogPositionOf;
use openraft::storage::RaftStateMachine;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// All log should be applied to state machine.
///
/// What does this test do?
///
/// - bring a cluster with 3 voter and 2 learner.
/// - check last_membership in state machine.

#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn state_machine_apply_membership() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    for i in 0..=0 {
        let (_sto, mut sm) = router.get_storage_handle(&i)?;
        assert_eq!(
            Some(AtLogPositionOf::<openraft_memstore::TypeConfig, _>::new(
                log_id(0, 0, 0),
                Membership::new_with_defaults(vec![btreeset! {0}], [])
            )),
            sm.applied_state().await?.last_membership
        );
    }

    // Sync some new nodes.
    router.new_raft_node(1).await?;
    router.new_raft_node(2).await?;
    router.new_raft_node(3).await?;
    router.new_raft_node(4).await?;

    tracing::info!(log_index, "--- adding new nodes to cluster");
    {
        router.add_learner(0, 1).await?;
        router.add_learner(0, 2).await?;
        router.add_learner(0, 3).await?;
        router.add_learner(0, 4).await?;
    }
    log_index += 4;
    router.wait(&0).applied_index(Some(log_index), "add learner").await?;

    tracing::info!(log_index, "--- changing cluster config");
    let node = router.get_raft_handle(&0)?;
    for id in [1, 2] {
        router.wait(&0).replication(id, Some(log_index), 0).await?;
    }
    node.change_membership([0, 1, 2], false).await?;

    log_index += 2;

    tracing::info!(log_index, "--- every node receives joint log");
    for i in 0..5 {
        router
            .wait(&i)
            .metrics(|x| x.last_applied.index() >= Some(log_index - 1), "joint log applied")
            .await?;
    }

    tracing::info!(log_index, "--- only 3 node applied membership config");
    for i in 0..3 {
        router
            .wait(&i)
            .metrics(|x| x.last_applied.index() == Some(log_index), "uniform log applied")
            .await?;

        let (_sto, mut sm) = router.get_storage_handle(&i)?;
        let last_membership = sm.applied_state().await?.last_membership;
        assert_eq!(
            Some(AtLogPositionOf::<openraft_memstore::TypeConfig, _>::new(
                log_id(1, 0, log_index),
                Membership::new_with_defaults(vec![btreeset! {0, 1, 2}], btreeset! {3,4})
            )),
            last_membership
        );
    }

    Ok(())
}
