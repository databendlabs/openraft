use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::ClientWriteError;
use openraft::errors::ForwardReason;
use openraft::errors::RaftError;
use openraft::impls::ProgressResponder;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::IntoMemClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// A leader with an expired quorum lease rejects new writes without abandoning pending writes or
/// its ability to recover the lease.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn client_write_requires_valid_quorum_lease() -> Result<()> {
    // Periodic heartbeats are off, so the leader lease must outlast each step on a loaded machine,
    // up to the sleep that lets it run out.
    let config = Config {
        heartbeat_interval: 20,
        election_timeout_min: 1001,
        election_timeout_max: 1002,
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config.clone())?;
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;
    let n0 = router.get_raft_handle(&0)?;

    router.set_unreachable(1, true);
    router.set_unreachable(2, true);

    let (responder, pending_rx) = ProgressResponder::complete_only();
    n0.client_write_ff(ClientRequest::make_request("pending", 1), Some(responder)).await?;
    log_index += 1;
    n0.wait(timeout()).log_index(Some(log_index), "pending write appended").await?;

    tracing::info!("let the leader lease run out while nodes 1 and 2 are unreachable");
    TypeConfig::sleep(Duration::from_millis(config.election_timeout_max)).await;

    let rejected = TypeConfig::timeout(
        Duration::from_millis(100),
        n0.client_write(ClientRequest::make_request("rejected", 2)),
    )
    .await
    .expect("an expired leader lease rejects a new write")
    .unwrap_err();

    let RaftError::APIError(ClientWriteError::ForwardToLeader(forward)) = rejected else {
        panic!("expected ForwardToLeader");
    };
    assert_eq!(ForwardReason::LeaseExpired, forward.reason);

    let metrics = n0.metrics().borrow_watched().clone();
    assert_eq!(ServerState::Leader, metrics.state);
    assert_eq!(Some(0), metrics.current_leader);
    assert_eq!(Some(log_index), metrics.last_log_index);

    router.set_unreachable(1, false);
    router.set_unreachable(2, false);

    let refresh_started = TypeConfig::now();
    n0.trigger().heartbeat().await?;
    n0.wait(timeout()).leader_with_quorum_acked(Some(refresh_started), "leader lease recovered").await?;

    let recovered = n0.client_write(ClientRequest::make_request("recovered", 3)).await?;
    log_index += 1;
    assert_eq!(log_id(1, 0, log_index), recovered.log_id);

    let pending = pending_rx.await??;
    assert_eq!(log_id(1, 0, log_index - 1), pending.log_id);

    Ok(())
}
