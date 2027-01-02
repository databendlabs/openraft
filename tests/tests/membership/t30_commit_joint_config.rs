use std::collections::BTreeSet;
use std::pin::pin;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use futures::future::Either;
use futures::future::select;
use maplit::btreeset;
use openraft::Config;
use openraft::EntryPayload;
use openraft::LogIdOptionExt;
use openraft::storage::RaftLogReaderExt;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::MemNodeId;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::expect_timeout;
use crate::fixtures::long_lease;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// The old single-voter quorum cannot commit the joint entry while both promoted learners are
/// isolated.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn commit_joint_config_during_0_to_012() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        allow_unvalidated_voters: true,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- bring up node 0 as leader, with nodes 1 and 2 as learners");
    let log_index = router.new_cluster([0], [1, 2]).await?;

    tracing::info!(log_index, "--- isolate nodes 1 and 2 to prevent a quorum of [0,1,2]");
    {
        router.set_network_error(1, true);
        router.set_network_error(2, true);
    }

    assert_joint_change_stalls(&router, log_index + 1, btreeset! {0}, btreeset! {0, 1, 2}).await
}

/// The old quorum cannot commit joint consensus when only the shared voter can vote in the new set.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn commit_joint_config_during_012_to_234() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        allow_unvalidated_voters: true,
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- bring up all five nodes as voters before partitioning the cluster");
    let log_index = router.new_cluster([0, 1, 2, 3, 4], []).await?;

    tracing::info!(log_index, "--- isolate nodes 3 and 4 to prevent a quorum of [2,3,4]");
    {
        router.set_network_error(3, true);
        router.set_network_error(4, true);
    }

    tracing::info!(
        log_index,
        "--- establish [0,1,2] as voters and retain nodes 3 and 4 as learners"
    );
    let log_index = {
        let leader = router.get_raft_handle(&0)?;
        let response = leader.change_membership([0, 1, 2], true).await?;
        let index = response.log_id.index();
        router.wait_applied_at_least([0, 1, 2], index, "cluster of 0,1,2").await?;
        index
    };

    assert_joint_change_stalls(&router, log_index + 1, btreeset! {0, 1, 2}, btreeset! {2, 3, 4}).await
}

async fn assert_joint_change_stalls(
    router: &RaftRouter,
    joint_index: u64,
    old_voters: BTreeSet<MemNodeId>,
    new_voters: BTreeSet<MemNodeId>,
) -> Result<()> {
    let leader = router.get_raft_handle(&0)?;
    let proposal = leader.change_membership(new_voters.clone(), false);
    let observe = async {
        tracing::info!(
            joint_index,
            ?old_voters,
            ?new_voters,
            "--- require the joint entry in the effective configuration and log"
        );
        {
            let metrics = router
                .wait(&0)
                .metrics(
                    |m| m.membership.last_log_id().index() == Some(joint_index),
                    "joint membership becomes effective",
                )
                .await?;
            let effective = metrics.membership.last.as_ref().context("effective joint membership is absent")?;
            let joint_log_id = &effective.log_id;
            assert_eq!(effective.payload.get_joint_config().as_slice(), &[
                old_voters, new_voters
            ]);

            let mut progress = leader.watch_log_progress();
            TypeConfig::timeout(
                timeout().unwrap(),
                progress.wait_until(|point| {
                    point.as_ref().is_some_and(|point| point.last_log_id.as_ref() == Some(joint_log_id))
                }),
            )
            .await
            .context("leader did not flush the joint entry")??;

            let (mut store, _) = router.get_storage_handle(&0)?;
            let entry = store.try_get_log_entry(joint_index).await?.context("joint entry missing from leader log")?;
            assert_eq!(&entry.log_id, joint_log_id);
            let EntryPayload::Membership(membership) = entry.payload else {
                anyhow::bail!("expected a membership entry at {joint_index}, got {:?}", entry.payload);
            };
            assert_eq!(membership, effective.payload);
        }

        tracing::info!(
            joint_index,
            "--- require the leader's commit frontier to stay below the joint entry"
        );
        {
            expect_timeout(
                router
                    .wait_with_timeout(&0, Duration::from_secs(1))
                    .committed_index_at_least(Some(joint_index), "joint entry committed without a new quorum")
                    .await,
            )
        }
    };

    match select(pin!(proposal), pin!(observe)).await {
        Either::Left((result, _)) => {
            anyhow::bail!("membership proposal completed while the new quorum was unavailable: {result:?}")
        }
        Either::Right((result, _)) => result,
    }
}
