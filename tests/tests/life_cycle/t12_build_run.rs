use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::Raft;
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::Node;
use crate::fixtures::RaftRouter;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// A built Raft node does not process state machine requests or campaign until `run()`.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn build_then_run() -> Result<()> {
    let config = Config {
        election_timeout_min: 100,
        election_timeout_max: 200,
        enable_heartbeat: false,
        enable_leader_restore: Some(false),
        ..Default::default()
    };

    let mut router = RaftRouter::new(config.clone())?;

    tracing::info!("--- create an initialized node whose persisted membership permits campaigning");
    let (log_store, sm) = {
        router.new_cluster([0], []).await?;
        let Node {
            log_store,
            state_machine: sm,
            ..
        } = router.stop_node(0).await?;
        (log_store, sm)
    };

    tracing::info!("--- a node shut down before run stays stopped");
    {
        let (log_store, sm) = router.new_store();
        let unstarted = Raft::build(1, Arc::new(config.clone()), router.clone(), log_store, sm).await?;
        let result = unstarted.raft().try_shutdown().await;
        assert_eq!(Ok(()), result);

        let node = unstarted.run();
        let result = node.try_shutdown().await;
        assert_eq!(Ok(()), result);
        node.shutdown().await?;
    }

    tracing::info!("--- build the node and queue a state machine request before run");
    let unstarted = Raft::build(0, Arc::new(config), router, log_store, sm).await?;
    let invoked = Arc::new(AtomicBool::new(false));
    let invoked_for_worker = invoked.clone();
    {
        let raft = unstarted.raft();
        raft.external_state_machine_request(move |_sm| {
            Box::pin(async move {
                invoked_for_worker.store(true, Ordering::SeqCst);
            })
        })
        .await?;

        tracing::info!("let 400 ms pass, in which a worker would run the request");
        TypeConfig::sleep(Duration::from_millis(400)).await;
        let invoked_before_run = invoked.load(Ordering::SeqCst);
        assert!(!invoked_before_run);
        let server_state = raft.metrics().borrow_watched().state;
        assert_ne!(ServerState::Leader, server_state);
    }

    tracing::info!("--- run with elections disabled; the queued state machine request executes");
    let node = {
        unstarted.raft().runtime_config().elect(false);
        let node = unstarted.run();
        let worker_request = node.with_state_machine(|_sm| Box::pin(async {}));
        let worker_result = TypeConfig::timeout(Duration::from_secs(2), worker_request).await?;
        worker_result?;
        let invoked_after_run = invoked.load(Ordering::SeqCst);
        assert!(invoked_after_run);
        tracing::info!("let 400 ms pass, in which node 0 would elect itself if elections were on");
        TypeConfig::sleep(Duration::from_millis(400)).await;
        let server_state = node.metrics().borrow_watched().state;
        assert_ne!(ServerState::Leader, server_state);
        node
    };

    tracing::info!("--- enable elections; the recovered single voter can now become leader");
    {
        node.runtime_config().elect(true);
        node.wait(timeout()).state(ServerState::Leader, "started by run").await?;
    }

    node.shutdown().await?;
    Ok(())
}
