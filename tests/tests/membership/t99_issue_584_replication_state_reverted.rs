use anyhow::Result;
use openraft::Config;
use openraft::SnapshotPolicy;
use openraft::async_runtime::Select2;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_rule::RpcRule;
use crate::fixtures::ut_harness;

/// Promoting a caught-up learner preserves its matched log when replication progress is rebuilt.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn t99_issue_584_replication_state_reverted() -> Result<()> {
    let config = Config {
        snapshot_policy: SnapshotPolicy::Never,
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let log_index = router.new_cluster([0], [1]).await?;
    let leader = router.get_raft_handle(&0)?;

    let target = 500;
    tracing::info!(log_index, target, "--- establish the matched log for learner 1");
    let matched = {
        router.client_request_many(0, "foo", (target - log_index) as usize).await?;
        router.wait(&1).applied_index(Some(target), "learner applies the initial writes").await?;
        let metrics = router.wait(&0).replication(1, Some(target), 0).await?;
        metrics.replication.unwrap()[&1].expect("caught-up learner has a matched log")
    };

    tracing::info!(%matched, "--- observe promotion before any new append can obscure a reset");
    let (blocked, promoting) = {
        let blocked = router.add_rpc_rule(RpcRule::new(0, 1, RpcKind::AppendEntries));
        let mut promoting = Box::pin(leader.change_membership([0, 1], false));
        let wait = router.wait(&0);
        let effective = wait.voter_ids([0, 1], "leader reports the effective promotion");
        let metrics = match TypeConfig::select2(promoting.as_mut(), effective).await {
            Select2::First(res) => panic!("promotion returned while replication was blocked: {res:?}"),
            Select2::Second(res) => res?,
        };
        let replication = metrics.replication.expect("node 0 remains leader");
        assert_eq!(
            Some(&Some(matched)),
            replication.get(&1),
            "promotion reset node 1's matched log"
        );
        (blocked, promoting)
    };

    tracing::info!(%matched, "--- restore replication and wait for node 1 to apply its promotion");
    {
        router.remove_rpc_rule(blocked);
        let response = TypeConfig::timeout(WAIT_TIMEOUT, promoting).await??;
        let metrics =
            router.wait(&1).applied_index(Some(response.log_id.index()), "node 1 applies its promotion").await?;
        assert_eq!(
            Some(&response.log_id),
            metrics.committed_membership_config.log_id().as_ref()
        );
        assert!(metrics.committed_membership_config.voter_ids().any(|id| id == 1));
    }

    tracing::info!("--- verify replication and application of a write after promotion");
    {
        let response = router.client_request(0, "after-promotion", 0).await?;
        let index = response.log_id.index();
        router.wait(&0).replication(1, Some(index), 0).await?;
        let metrics = router.wait(&1).applied_index(Some(index), "node 1 applies the later write").await?;
        assert_eq!(Some(response.log_id), metrics.last_applied);
    }

    Ok(())
}
