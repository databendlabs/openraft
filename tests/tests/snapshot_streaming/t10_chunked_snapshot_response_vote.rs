use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use anyhow::Result;
use openraft::Config;
use openraft::Vote;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::Infallible;
use openraft::errors::RPCError;
use openraft::storage::RaftLogStorage;
use openraft::type_config::TypeConfigExt;
use openraft_legacy::network_v1::InstallSnapshotRequest;
use openraft_legacy::network_v1::SnapshotMeta;
use openraft_memstore::OperationGate;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_response::RpcResponse;
use crate::fixtures::ut_harness;

/// The size of each snapshot chunk, small enough to split the snapshot into several chunks.
const CHUNK_SIZE: usize = 10;

/// A receiver whose vote is lower than the leader's answers each intermediate chunk with that
/// lower vote. The legacy chunk sender goes on to the final chunk, and the receiver installs the
/// whole snapshot from one transfer.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn chunked_snapshot_to_lower_vote_receiver() -> Result<()> {
    let leader_vote = Vote::new_committed(1, 0);
    let (mut router, snapshot_gate, append_gate, snapshot_index) = pause_snapshot_to_learner().await?;
    let log_index = snapshot_index + 1;

    tracing::info!(
        log_index,
        "--- bring up node 1 again with empty storage, so its vote is lower than the leader's"
    );
    let (initial_vote, response_votes) = {
        router.new_raft_node(1).await?;
        let n1 = router.get_raft_handle(&1)?;
        let initial_vote = n1.metrics().borrow_watched().vote;
        assert!(
            initial_vote < leader_vote,
            "node 1 starts with a lower vote: {}",
            initial_vote
        );

        let response_votes = Arc::new(Mutex::new(Vec::new()));
        let recorded = response_votes.clone();
        router
            .set_rpc_post_hook(RpcKind::InstallSnapshot, move |call| {
                let RpcResponse::InstallSnapshot(response) = &call.response else {
                    unreachable!("the hook is set only for chunks: {}", call.response);
                };
                recorded.lock().unwrap().push(response.vote);
                futures::future::ready(Ok(()))
            })
            .await;
        (initial_vote, response_votes)
    };

    tracing::info!(
        log_index,
        "--- release the snapshot, which node 1 can install only from a complete transfer"
    );
    {
        snapshot_gate.release();
        router.wait(&1).snapshot(log_id(1, 0, snapshot_index), "node 1 installs the snapshot").await?;
    }

    tracing::info!(
        log_index,
        "--- the sender sent every chunk of one transfer, though node 1 answered them with a lower vote"
    );
    {
        let leader = router.get_raft_handle(&0)?;
        let snapshot = leader.get_snapshot().await?.unwrap();
        let bytes = snapshot.snapshot.get_ref().clone();
        let meta = snapshot.meta.clone();
        assert!(
            bytes.len() > CHUNK_SIZE,
            "the snapshot takes more than one chunk: {} bytes",
            bytes.len()
        );

        let requests = router.snapshot_chunks();
        let snapshot_id = requests[0].meta.snapshot_id.clone();
        let wire_meta = SnapshotMeta::new(meta.clone(), snapshot_id);
        let mut expected = Vec::new();
        for (index, chunk) in bytes.chunks(CHUNK_SIZE).enumerate() {
            let offset = index * CHUNK_SIZE;
            let done = offset + chunk.len() == bytes.len();
            let request = InstallSnapshotRequest {
                vote: leader_vote,
                meta: wire_meta.clone(),
                offset: offset as u64,
                data: chunk.to_vec(),
                done,
            };
            expected.push(request);
        }
        assert_eq!(expected, requests);

        // The answer to the final chunk may reach the hook after node 1 reports the snapshot. Each
        // earlier answer reached it before the sender sent the next chunk.
        let intermediate = expected.len() - 1;
        let response_votes = response_votes.lock().unwrap().clone();
        assert_eq!(vec![initial_vote; intermediate], response_votes[..intermediate]);

        let n1 = router.get_raft_handle(&1)?;
        let installed = n1.get_snapshot().await?.unwrap();
        assert_eq!(meta, installed.meta);
        let installed_bytes = installed.snapshot.into_inner();
        assert_eq!(bytes, installed_bytes);
    }

    tracing::info!(
        log_index,
        "--- release AppendEntries, and node 1 catches up to the learner log"
    );
    {
        append_gate.release();
        router.wait(&1).applied_index(Some(log_index), "node 1 applies the learner log").await?;
    }

    Ok(())
}

/// A receiver whose vote is greater than the leader's answers the first chunk with that vote. The
/// legacy chunk sender ends the transfer there, and the leader takes the higher vote.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn chunked_snapshot_to_higher_vote_receiver() -> Result<()> {
    let higher_vote = Vote::new(2, 1);
    let (mut router, snapshot_gate, _append_gate, snapshot_index) = pause_snapshot_to_learner().await?;

    tracing::info!(
        snapshot_index,
        %higher_vote,
        "--- bring up node 1 again, with a vote greater than the leader's"
    );
    {
        let (mut log_store, sm) = router.new_store();
        log_store.save_vote(&higher_vote).await?;
        router.new_raft_node_with_sto(1, log_store, sm).await?;
    }

    tracing::info!(
        snapshot_index,
        "--- release the snapshot, and node 0 takes the higher vote of node 1"
    );
    {
        snapshot_gate.release();
        router.wait(&0).vote(higher_vote, "node 0 takes the higher vote").await?;
    }

    tracing::info!(
        snapshot_index,
        "--- the sender stopped after the first chunk, and node 1 installed nothing"
    );
    {
        let requests = router.snapshot_chunks();
        let sent: Vec<_> = requests.iter().map(|request| (request.offset, request.done)).collect();
        assert_eq!(vec![(0, false)], sent);

        let n1 = router.get_raft_handle(&1)?;
        let installed = n1.get_snapshot().await?;
        assert!(installed.is_none(), "node 1 installs no snapshot");
    }

    Ok(())
}

/// Bring up node 0 with a snapshot of all its logs, purge them, and add learner 1. The first
/// AppendEntries request to node 1 raises its vote to the leader's. The snapshot transfer to node 1
/// then pauses at the returned snapshot gate, and every later AppendEntries request at the returned
/// append gate. Node 1 is stopped, so that each case brings up a node 1 of its own to receive the
/// chunks.
///
/// Returns the router, the snapshot gate, the append gate, and the index of the last log in the
/// snapshot. The learner log follows at the next index.
async fn pause_snapshot_to_learner() -> Result<(RaftRouter, OperationGate, OperationGate, u64)> {
    let leader_vote = Vote::new_committed(1, 0);
    let config = Config {
        snapshot_max_chunk_size: CHUNK_SIZE as u64,
        enable_heartbeat: false,
        enable_elect: false,
        max_in_snapshot_log_to_keep: 0,
        ..Default::default()
    };
    let mut router = RaftRouter::builder(config)?.chunked_snapshots().build();

    tracing::info!("--- bring up a single node cluster");
    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(
        log_index,
        "--- snapshot node 0 and purge its logs, so a new learner needs the snapshot"
    );
    let snapshot_index = {
        log_index += router.client_request_many(0, "0", 5).await?.count;

        let n0 = router.get_raft_handle(&0)?;
        n0.trigger().snapshot().await?;
        router.wait(&0).snapshot(log_id(1, 0, log_index), "node 0 builds a snapshot").await?;
        n0.trigger().purge_log(log_index).await?;
        router.wait(&0).purged(Some(log_id(1, 0, log_index)), "node 0 purges its snapshot logs").await?;
        log_index
    };

    tracing::info!(
        log_index,
        "--- add learner 1: let only its first AppendEntries request through, and pause the snapshot"
    );
    let (snapshot_gate, append_gate) = {
        let snapshot_gate = OperationGate::default();
        let hook_gate = snapshot_gate.clone();
        router
            .set_rpc_pre_hook(RpcKind::InstallFullSnapshot, move |_call| {
                let gate = hook_gate.clone();
                async move {
                    gate.block().await;
                    Ok::<(), RPCError<TypeConfig, Infallible>>(())
                }
            })
            .await;

        let append_gate = OperationGate::default();
        let hook_gate = append_gate.clone();
        let first_sent = Arc::new(AtomicBool::new(false));
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |_call| {
                let gate = hook_gate.clone();
                let is_first = !first_sent.swap(true, Ordering::SeqCst);
                async move {
                    if !is_first {
                        gate.block().await;
                    }
                    Ok::<(), RPCError<TypeConfig, Infallible>>(())
                }
            })
            .await;

        router.new_raft_node(1).await?;
        let n0 = router.get_raft_handle(&0)?;
        n0.add_learner(1, (), false).await?;

        TypeConfig::timeout(WAIT_TIMEOUT, snapshot_gate.entered()).await?;
        router.wait(&1).vote(leader_vote, "the first request raises the vote of node 1").await?;
        (snapshot_gate, append_gate)
    };

    tracing::info!(
        log_index,
        "--- stop node 1, which already holds the leader's vote, before the chunks reach it"
    );
    {
        router.stop_node(1).await?;
    }

    Ok((router, snapshot_gate, append_gate, snapshot_index))
}
