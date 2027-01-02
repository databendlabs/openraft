use anyhow::Result;
use openraft::Config;
use openraft::LogIdOptionExt;
use openraft::storage::RaftLogReader;

use crate::fixtures::RaftRouter;
use crate::fixtures::ut_harness;

/// Replication should stop after a follower is removed from membership.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn stop_replication_to_removed_follower() -> Result<()> {
    let config = Config {
        enable_heartbeat: true,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    tracing::info!(log_index, "--- add node 3,4");

    router.new_raft_node(3).await?;
    router.new_raft_node(4).await?;

    router.add_learner(0, 3).await?;
    router.add_learner(0, 4).await?;
    log_index += 2;
    for id in [0, 1, 2] {
        router.wait(&id).applied_index(Some(log_index), "cluster of 2 learners").await?;
    }

    tracing::info!(log_index, "--- changing config to 0,3,4");
    {
        for id in [3, 4] {
            router.wait(&0).replication(id, Some(log_index), 0).await?;
        }
        let node = router.get_raft_handle(&0)?;
        node.change_membership([0, 3, 4], false).await?;
        log_index += 2;

        for i in [0, 3, 4] {
            router
                .wait(&i)
                .metrics(
                    |x| x.last_log_index >= Some(log_index),
                    "new cluster nodes recv 2 change-membership logs",
                )
                .await?;
        }

        let res1 = router
            .wait(&1)
            .metrics(
                |x| x.last_log_index >= Some(log_index - 1),
                "removed node-1 recv at least 1 change-membership log",
            )
            .await;

        let res2 = router
            .wait(&2)
            .metrics(
                |x| x.last_log_index >= Some(log_index - 1),
                "removed node-2 recv at least 1 change-membership log",
            )
            .await;

        tracing::info!("result waiting for node-1: {:?}", res1);
        tracing::info!("result waiting for node-2: {:?}", res2);

        assert!(
            res1.is_ok() || res2.is_ok(),
            "committing the first membership log only need to replication to one of node-1 and node-2. node-1 res: {:?}; node-2 res: {:?}",
            res1,
            res2
        );
    }

    tracing::info!(log_index, "--- wait for leader 0 to drop replication targets 1 and 2");
    {
        router
            .wait(&0)
            .metrics(
                |m| m.replication.as_ref().is_some_and(|r| !r.contains_key(&1) && !r.contains_key(&2)),
                "leader stopped replication to both removed followers",
            )
            .await?;
    }

    let first_write_index = log_index + 1;
    tracing::info!(first_write_index, "--- write to new cluster");
    {
        let n = 10;
        router.client_request_many(0, "after_change", n).await?;
        log_index += n as u64;

        for i in &[0, 3, 4] {
            router
                .wait(i)
                .metrics(
                    |x| x.last_applied.index() >= Some(log_index),
                    "new cluster recv new logs",
                )
                .await?;
        }
    }

    tracing::info!(
        first_write_index,
        log_index,
        "--- check that nodes 1 and 2 stored none of the new writes"
    );
    {
        for id in [1, 2] {
            let (mut store, _) = router.get_storage_handle(&id)?;
            let entries = store.try_get_log_entries(first_write_index..=log_index).await?;
            assert!(
                entries.is_empty(),
                "removed node {id} stored post-removal entries: {entries:?}"
            );
        }
    }

    Ok(())
}
