use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context;
use openraft::Config;
use openraft::async_runtime::WatchReceiver;
use openraft::entry::RaftEntry;
use openraft::type_config::OneshotSender;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::rpc_response::RpcResponse;
use crate::fixtures::ut_harness;

/// A heartbeat reply handled after newer replication progress does not rewind that progress.
///
/// Issue #1500: a heartbeat checked `prev_log_id = committed`, which a lagging follower may not
/// have yet. The follower's conflict, handled after it caught up, looked like a log reversion and
/// panicked the leader. A heartbeat now checks the follower's confirmed match instead.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn t99_issue_1500_heartbeat_cause_reversion_panic() -> anyhow::Result<()> {
    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        allow_log_reversion: Some(false),
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- bring up a cluster of 3 voters");
    let log_index = router.new_cluster([0, 1, 2], []).await?;
    let leader = router.get_raft_handle(&0)?;
    let next_log_id = log_id(1, 0, log_index + 1);

    tracing::info!(
        %next_log_id,
        "--- hold node 2's copy of the next entry, its heartbeat reply, and its later commit-only replies"
    );
    let (entry_tx, entry_held) = TypeConfig::oneshot();
    let (release_entry, entry_released) = TypeConfig::oneshot();
    let (reply_tx, reply_held) = TypeConfig::oneshot();
    let (release_reply, reply_released) = TypeConfig::oneshot();
    let (release_commit_only, commit_only_released) = TypeConfig::watch_channel(());
    {
        let entry = Mutex::new(Some((entry_tx, entry_released)));
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| {
                let RpcRequest::AppendEntries(request) = call.request else {
                    unreachable!("AppendEntries hook received another request kind");
                };
                let last = request.entries.last().map(|entry| entry.log_id());
                let gate = if call.to == 2 && last == Some(next_log_id) {
                    entry.lock().unwrap().take()
                } else {
                    None
                };
                async move {
                    if let Some((held, released)) = gate {
                        held.send(()).expect("the test waits for node 2's copy of the entry");
                        released.await.expect("the test releases node 2's copy of the entry");
                    }
                    Ok(())
                }
            })
            .await;

        // A commit-only reply answers an RPC sent after the heartbeat, so it could refresh node 2's
        // clock before the old reply does, and pass for it.
        let reply = Mutex::new(Some((reply_tx, reply_released)));
        router
            .set_rpc_post_hook(RpcKind::AppendEntries, move |call| {
                let RpcRequest::AppendEntries(request) = call.request else {
                    unreachable!("AppendEntries hook received another request kind");
                };
                let RpcResponse::AppendEntries(response) = call.response else {
                    unreachable!("AppendEntries hook received another response kind");
                };
                let heartbeat = if call.to == 2 && call.is_heartbeat {
                    reply.lock().unwrap().take()
                } else {
                    None
                };
                let commit_only = call.to == 2
                    && !call.is_heartbeat
                    && request.entries.is_empty()
                    && request.leader_commit == Some(next_log_id);
                let commit_only = commit_only.then(|| commit_only_released.clone());
                async move {
                    if let Some((held, released)) = heartbeat {
                        held.send((request, response)).expect("the test waits for node 2's heartbeat reply");
                        released.await.expect("the test releases node 2's heartbeat reply");
                    }
                    if let Some(mut released) = commit_only {
                        // Returns once the test drops `release_commit_only`.
                        released.changed().await.ok();
                    }
                    Ok(())
                }
            })
            .await;
    }

    tracing::info!(%next_log_id, "--- write the next entry; it commits through node 1 while node 2's copy is held");
    {
        let response = router.client_request(0, "foo", 1).await?;
        assert_eq!(next_log_id, response.log_id);
        TypeConfig::timeout(WAIT_TIMEOUT, entry_held)
            .await
            .context("node 2's copy of the entry is not held")??;
    }

    tracing::info!(%next_log_id, "--- send a heartbeat while node 2 lacks the committed entry, and hold the reply");
    let heartbeat_at = {
        tracing::info!("let the clock move, so that every RPC to node 2 so far was sent before `heartbeat_at`");
        TypeConfig::sleep(Duration::from_millis(1)).await;
        let heartbeat_at = TypeConfig::now();
        leader.trigger().heartbeat().await?;

        let held = TypeConfig::timeout(WAIT_TIMEOUT, reply_held).await;
        let (request, response) = held.context("node 2 did not answer the heartbeat")??;
        tracing::info!(%request, ?response, "node 2 answered the heartbeat");
        assert_eq!(
            Some(next_log_id),
            request.leader_commit,
            "the heartbeat advertises the entry node 2 lacks"
        );
        heartbeat_at
    };

    tracing::info!(%next_log_id, "--- deliver the entry to node 2 and wait for the leader to record the newer match");
    {
        release_entry.send(()).expect("node 2's copy of the entry is held");
        router.wait(&0).replication(2, Some(next_log_id.index), 0).await?;
    }

    tracing::info!(%next_log_id, "--- deliver the old heartbeat reply after the newer match");
    {
        release_reply.send(()).expect("node 2's heartbeat reply is held");

        // Only the old reply answers an RPC to node 2 sent after `heartbeat_at`.
        let metrics = router
            .wait(&0)
            .metrics(
                |m| {
                    let acked = m.heartbeat.as_ref().and_then(|acks| acks.get(&2)).copied().flatten();
                    acked.is_some_and(|acked| acked.into_inner() >= heartbeat_at)
                },
                "the leader handled node 2's old heartbeat reply",
            )
            .await?;
        let replication = metrics.replication.as_ref().expect("a leader reports replication");
        assert_eq!(
            Some(&Some(next_log_id)),
            replication.get(&2),
            "the old reply keeps node 2's newer match"
        );
    }

    tracing::info!(%next_log_id, "--- release node 2's commit-only replies; a new write still reaches node 2");
    {
        drop(release_commit_only);
        router.clear_rpc_pre_hook(RpcKind::AppendEntries).await;
        router.clear_rpc_post_hook(RpcKind::AppendEntries).await;

        let response = router.client_request(0, "bar", 1).await?;
        router.wait(&0).replication(2, Some(response.log_id.index), 0).await?;
    }

    Ok(())
}
