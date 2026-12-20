use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::ut_harness;

/// Enable heartbeat, heartbeat should be replicated.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn enable_heartbeat() -> Result<()> {
    // Setup test dependencies.
    let config = Config {
        enable_heartbeat: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let log_index = router.new_cluster([0, 1, 2], [3]).await?;
    let _ = log_index;

    let node0 = router.get_raft_handle(&0)?;
    node0.runtime_config().heartbeat(true);

    for _i in 0..3 {
        let now = TypeConfig::now();
        tracing::info!("let 500 ms pass, in which heartbeats reach every follower");
        TypeConfig::sleep(Duration::from_millis(500)).await;

        for node_id in [1, 2, 3] {
            // no new log will be sent, .
            router
                .wait(&node_id)
                .applied_index_at_least(Some(log_index), format!("node {} emit heartbeat log", node_id))
                .await?;

            let last_modified = router.with_raft_state(node_id, |state| state.vote_last_modified()).await?;
            assert!(
                last_modified > Some(now),
                "node {node_id} did not renew its leader lease after {now:?}: {last_modified:?}"
            );
        }
    }

    Ok(())
}
