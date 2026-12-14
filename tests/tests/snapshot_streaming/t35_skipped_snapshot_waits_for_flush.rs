use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::Raft;
use openraft::Vote;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::SnapshotResponse;
use openraft::testing::blank_ent;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::HeldFlushLogStore;
use crate::fixtures::Hold;
use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// A follower does not install a snapshot whose logs it has committed, but it answers the snapshot
/// only once those logs are flushed: the answer tells the leader that the follower stores them.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn skipped_snapshot_waits_for_flush() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };
    // The router serves only as the network factory: this follower sends no RPC.
    let router = RaftRouter::new(config.clone())?;
    let (inner, state_machine) = openraft_memstore::new_mem_store();
    let (log_store, mut held) = HeldFlushLogStore::new(inner, Hold::Every);
    let config = Arc::new(config.validate()?);
    let raft = Raft::new(1, config, router, log_store, state_machine).await?;
    let vote = Vote::new_committed(1, 0);

    tracing::info!("--- append logs 0 and 1 with commit 1, while the store holds the flush");
    let (append, flush) = {
        let request = AppendEntriesRequest {
            vote,
            prev_log_id: None,
            entries: vec![blank_ent::<TypeConfig>(1, 0, 0), blank_ent::<TypeConfig>(1, 0, 1)],
            leader_commit: Some(log_id(1, 0, 1)),
        };
        let r = raft.clone();
        let append = TypeConfig::spawn(async move { r.append_entries(request).await });

        let committed = log_id(1, 0, 1);
        raft.wait(Some(WAIT_TIMEOUT))
            .metrics(
                |m| m.local_committed.as_ref() == Some(&committed),
                "log 1 is committed locally",
            )
            .await?;
        let flush = held.try_next().expect("the append of logs 0 and 1 waits to flush");
        assert!(held.try_next().is_none(), "only the append of logs 0 and 1 is held");
        (append, flush)
    };

    tracing::info!("--- a snapshot up to log 1 is not installed, and its answer waits for the flush");
    let mut answer = {
        let snapshot = SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> {
            meta: SnapshotMetaOf::<TypeConfig> {
                last_log_id: Some(log_id(1, 0, 1)),
                last_membership: Default::default(),
                last_timestamp: Default::default(),
            },
            snapshot: Cursor::new(vec![]),
        };
        let r = raft.clone();
        let mut answer = TypeConfig::spawn(async move { r.install_full_snapshot(vote, snapshot).await });

        let waiting = TypeConfig::timeout(Duration::from_millis(200), &mut answer).await;
        assert!(waiting.is_err(), "the answer waits while logs 0 and 1 are not flushed");
        answer
    };

    tracing::info!("--- flush logs 0 and 1: the snapshot and the append are answered");
    {
        flush.io_completed(Ok(()));

        let response = TypeConfig::timeout(WAIT_TIMEOUT, &mut answer).await???;
        assert_eq!(SnapshotResponse::new(vote), response);
        let reply = TypeConfig::timeout(WAIT_TIMEOUT, append).await???;
        assert_eq!(Ok(Some(log_id(1, 0, 1))), reply);
    }

    raft.shutdown().await?;
    Ok(())
}

/// Skipping a snapshot makes progress even when the current vote has no log IO, as after a leader
/// change, a restart from durable logs, or a heartbeat behind the committed index.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn skipped_snapshot_responds_after_leader_change_or_restart() -> Result<()> {
    for (restart, heartbeat) in [(false, false), (true, false), (false, true)] {
        let config = Config {
            enable_tick: false,
            enable_elect: false,
            ..Default::default()
        };
        let router = RaftRouter::new(config.clone())?;
        let config = Arc::new(config.validate()?);
        let (log_store, state_machine) = openraft_memstore::new_mem_store();
        let mut raft = Raft::new(
            1,
            config.clone(),
            router.clone(),
            log_store.clone(),
            state_machine.clone(),
        )
        .await?;
        let vote = Vote::new_committed(1, 0);

        {
            let response = raft
                .append_entries(AppendEntriesRequest {
                    vote,
                    prev_log_id: None,
                    entries: vec![blank_ent::<TypeConfig>(1, 0, 0), blank_ent::<TypeConfig>(1, 0, 1)],
                    leader_commit: Some(log_id(1, 0, 1)),
                })
                .await?;
            assert!(response.is_ok(), "append accepted");
            raft.wait(Some(WAIT_TIMEOUT)).applied_index(Some(1), "logs applied").await?;
        }

        let vote = if restart {
            raft.shutdown().await?;
            raft = Raft::new(1, config, router, log_store, state_machine).await?;
            vote
        } else {
            Vote::new_committed(2, 2)
        };

        if heartbeat {
            let response = raft
                .append_entries(AppendEntriesRequest {
                    vote,
                    prev_log_id: Some(log_id(1, 0, 0)),
                    entries: vec![],
                    leader_commit: Some(log_id(1, 0, 1)),
                })
                .await?;
            assert!(response.is_ok(), "heartbeat accepted below the committed index");
        }

        {
            let snapshot = SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> {
                meta: SnapshotMetaOf::<TypeConfig> {
                    last_log_id: Some(log_id(1, 0, 1)),
                    last_membership: Default::default(),
                    last_timestamp: Default::default(),
                },
                snapshot: Cursor::new(vec![]),
            };
            let response = TypeConfig::timeout(WAIT_TIMEOUT, raft.install_full_snapshot(vote, snapshot)).await;
            assert!(
                response.is_ok(),
                "skipped snapshot did not answer: restart={restart}, heartbeat={heartbeat}"
            );
            assert_eq!(SnapshotResponse::new(vote), response.unwrap()?);
        }
        raft.shutdown().await?;
    }
    Ok(())
}
