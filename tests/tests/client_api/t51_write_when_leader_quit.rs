use anyhow::Result;
use openraft::Config;
use openraft::Vote;
use openraft::async_runtime::OneshotSender;
use openraft::errors::ClientWriteError;
use openraft::errors::ForwardReason;
use openraft::errors::ForwardToLeader;
use openraft::errors::RaftError;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendError;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::IntoMemClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// Client write will receive a [`LogEntryDiscarded`] error when the leader quits and its appended
/// log is reverted.
///
/// [`LogEntryDiscarded`]: openraft::errors::ClientWriteError::LogEntryDiscarded
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn write_when_leader_quit_and_log_revert() -> Result<()> {
    let config = Config {
        heartbeat_interval: 100,
        election_timeout_min: 200,
        election_timeout_max: 300,
        enable_tick: false,
        enable_elect: false,
        enable_heartbeat: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let log_index = router.new_cluster([0, 1], []).await?;

    tracing::info!(log_index, "--- block replication so that no log will be committed");
    router.set_unreachable(1, true);

    let (tx, rx) = TypeConfig::oneshot();

    tracing::info!(log_index, "--- write a log in another task");
    {
        let n0 = router.get_raft_handle(&0)?;
        TypeConfig::spawn(async move {
            let res = n0.client_write(ClientRequest::make_request("cli", 1)).await;
            tx.send(res).unwrap();
        });
    }

    tracing::info!(
        log_index,
        "--- wait for the leader to append the write and install its responder"
    );
    router.wait(&0).log_index(Some(log_index + 1), "the write is appended").await?;

    tracing::info!(log_index, "--- force node 0 to give up leadership");
    {
        let n0 = router.get_raft_handle(&0)?;
        let append_res = n0
            .append_entries(AppendEntriesRequest {
                // From node 2, with a higher term 10
                vote: Vote::new_committed(10, 1),
                // log_index+1 is the log index the client tries to write, in previous step.
                // This log conflict with the log the client written, will cause raft to revert log.
                prev_log_id: Some(log_id(10, 1, log_index + 1)),

                entries: vec![],
                leader_commit: None,
            })
            .await?;

        tracing::info!(log_index, "--- append_res: {:?}", append_res);
    }

    let write_res = rx.await?;
    tracing::info!(log_index, "--- write_res: {:?}", write_res);

    let raft_err = write_res.unwrap_err();
    let message = raft_err.to_string();
    assert_eq!(
        message,
        "log entry discarded on leader change; commit status unknown; application must deduplicate \
         retries; has to forward request to: Some(1), Some(()), reason: NotLeader"
    );

    let forward = ForwardToLeader {
        leader_id: Some(1),
        leader_node: Some(()),
        reason: ForwardReason::NotLeader,
    };
    assert_eq!(Some(&forward), raft_err.forward_to_leader());

    assert_eq!(
        raft_err,
        RaftError::APIError(ClientWriteError::LogEntryDiscarded(forward))
    );

    Ok(())
}

/// `RaftRouter::write_following_leader()` returns [`LogEntryDiscarded`] without resending the
/// write, whose commit status is unknown.
///
/// A resend would reach node 1, a follower of the old leader, and bounce between the two nodes
/// until the redirect limit returned a [`ForwardToLeader`] error instead.
///
/// [`LogEntryDiscarded`]: openraft::errors::ClientWriteError::LogEntryDiscarded
/// [`ForwardToLeader`]: openraft::errors::ClientWriteError::ForwardToLeader
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn write_following_leader_returns_log_entry_discarded() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        enable_heartbeat: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let log_index = router.new_cluster([0, 1], []).await?;

    tracing::info!(log_index, "--- block replication so that no log will be committed");
    router.set_unreachable(1, true);

    tracing::info!(log_index, "--- write through the redirect helper in another task");
    let write = {
        let client = router.clone();
        let write = TypeConfig::spawn(async move {
            let request = ClientRequest::make_request("cli", 1);
            client.write_following_leader(0, request).await
        });
        router.wait(&0).log_index(Some(log_index + 1), "write appended on node 0").await?;
        write
    };

    tracing::info!(log_index, "--- force node 0 to give up leadership and revert the write");
    {
        let n0 = router.get_raft_handle(&0)?;
        let response = n0
            .append_entries(AppendEntriesRequest {
                vote: Vote::new_committed(10, 1),
                prev_log_id: Some(log_id(10, 1, log_index + 1)),
                entries: vec![],
                leader_commit: None,
            })
            .await?;
        assert!(matches!(response, Err(AppendError::Conflict { .. })));
    }

    tracing::info!(log_index, "--- the helper returns the discarded write without a resend");
    {
        let result = TypeConfig::timeout(WAIT_TIMEOUT, write).await??;
        let error = result.expect_err("the write was discarded");
        let expected = ClientWriteError::LogEntryDiscarded(ForwardToLeader {
            leader_id: Some(1),
            leader_node: Some(()),
            reason: ForwardReason::NotLeader,
        });
        assert_eq!(RaftError::APIError(expected), error);
    }

    Ok(())
}

/// Client write will still receive an OK response, as soon as log is committed, even when leader is
/// switched.
///
/// [`ForwardToLeader`]: openraft::errors::ForwardToLeader
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn write_when_leader_switched() -> Result<()> {
    let config = Config {
        heartbeat_interval: 100,
        election_timeout_min: 200,
        election_timeout_max: 300,
        enable_tick: false,
        enable_elect: false,
        enable_heartbeat: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let log_index = router.new_cluster([0, 1], []).await?;

    tracing::info!(log_index, "--- block replication so that no log will be committed");
    router.set_unreachable(1, true);

    let (tx, rx) = TypeConfig::oneshot();

    tracing::info!(log_index, "--- write a log in another task");
    {
        let n0 = router.get_raft_handle(&0)?;
        TypeConfig::spawn(async move {
            let res = n0.client_write(ClientRequest::make_request("cli", 1)).await;
            tx.send(res).unwrap();
        });
    }

    tracing::info!(
        log_index,
        "--- wait for the leader to append the write and install its responder"
    );
    router.wait(&0).log_index(Some(log_index + 1), "the write is appended").await?;

    tracing::info!(log_index, "--- force node 0 to give up leadership, inform it to commit");
    {
        let n0 = router.get_raft_handle(&0)?;
        let append_res = n0
            .append_entries(AppendEntriesRequest {
                // From node 2, with a higher term 10
                vote: Vote::new_committed(10, 1),
                // log_index+1 is the log index the client tries to write, in previous step.
                // This matches the log on node-0.
                prev_log_id: Some(log_id(1, 0, log_index + 1)),

                entries: vec![],

                // Inform node-0 to commit the pending log.
                leader_commit: Some(log_id(1, 0, log_index + 1)),
            })
            .await?;

        dbg!(&append_res);
        tracing::info!(log_index, "--- append_res: {:?}", append_res);
    }

    let write_res = rx.await?;
    tracing::info!(log_index, "--- write_res: {:?}", write_res);

    let ok_resp = write_res?;
    assert_eq!(ok_resp.log_id, log_id(1, 0, log_index + 1), "client write committed");

    Ok(())
}
