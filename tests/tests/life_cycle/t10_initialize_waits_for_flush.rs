use std::io;
use std::sync::Arc;
use std::time::Duration;

use maplit::btreeset;
use openraft::Config;
use openraft::Raft;
use openraft::ServerState;
use openraft::StorageError;
use openraft::Vote;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::Fatal;
use openraft::errors::RaftError;
use openraft::storage::RaftLogReader;
use openraft::type_config::OneshotSender;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::HeldFlushLogStore;
use crate::fixtures::Hold;
use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// How long a test watches `initialize()` to show that it has not returned.
const PENDING: Duration = Duration::from_millis(500);

/// `initialize()` returns only after the membership log at index 0 is flushed.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn initialize_waits_for_the_membership_log_flush() -> anyhow::Result<()> {
    let config = Arc::new(
        Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..Default::default()
        }
        .validate()?,
    );
    let router = RaftRouter::new(config.as_ref().clone())?;
    let (log_store, sm) = openraft_memstore::new_mem_store();
    let (log_store, mut held) = HeldFlushLogStore::new(log_store, Hold::Next(1));
    let vote_save = held.hold_next_vote_save();
    let n1 = Raft::new(1, config, router.clone(), log_store, sm).await?;

    tracing::info!("--- initialize node 1; hold the flush of log 0 and the vote save of the election after it");
    let (init_tx, mut init_rx) = TypeConfig::oneshot();
    let flush = {
        let n1 = n1.clone();
        TypeConfig::spawn(async move {
            init_tx.send(n1.initialize(btreeset! {1}).await).ok();
        });
        let flush = held.next().await?;
        TypeConfig::timeout(WAIT_TIMEOUT, vote_save.entered).await??;
        flush
    };

    tracing::info!("--- initialize() does not return while log 0 is not flushed");
    {
        let got = TypeConfig::timeout(PENDING, &mut init_rx).await;
        assert!(
            got.is_err(),
            "initialize() returned before log 0 was flushed: {:?}",
            got
        );
    }

    tracing::info!("--- flush log 0 and release the vote save: initialize() returns Ok");
    {
        flush.io_completed(Ok(()));
        vote_save.release.send(()).ok();

        let got = TypeConfig::timeout(WAIT_TIMEOUT, init_rx).await??;
        assert_eq!(Ok(()), got);
        n1.wait(timeout()).applied_index(Some(1), "node 1 commits its blank log").await?;
    }

    n1.shutdown().await?;
    Ok(())
}

/// A failed flush of the membership log fails `initialize()` with the storage error.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn initialize_fails_when_the_membership_log_flush_fails() -> anyhow::Result<()> {
    check_membership_flush_failure(Some(PENDING)).await
}

async fn check_membership_flush_failure(hold_vote: Option<Duration>) -> anyhow::Result<()> {
    let config = Arc::new(
        Config {
            notification_channel_size: Some(1),
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..Default::default()
        }
        .validate()?,
    );
    let router = RaftRouter::new(config.as_ref().clone())?;
    let (log_store, sm) = openraft_memstore::new_mem_store();
    let mut vote_reader = log_store.clone();
    let (log_store, mut held) = HeldFlushLogStore::new(log_store, Hold::Next(1));
    let vote_save = held.hold_next_vote_save();
    let n1 = Raft::new(1, config, router.clone(), log_store, sm).await?;

    tracing::info!("--- initialize node 1; hold the flush of log 0 and the vote save of the election after it");
    let (init_tx, mut init_rx) = TypeConfig::oneshot();
    let flush = {
        let n1 = n1.clone();
        TypeConfig::spawn(async move {
            init_tx.send(n1.initialize(btreeset! {1}).await).ok();
        });
        let flush = held.next().await?;
        TypeConfig::timeout(WAIT_TIMEOUT, vote_save.entered).await??;
        flush
    };

    tracing::info!(
        ?hold_vote,
        "--- fail the flush of membership log (0, 1, 0) while the term-1 vote for node 1 is held"
    );
    let expected = {
        let failure = io::Error::other("injected flush failure");
        let source = TypeConfig::err_from_error(&failure);
        let membership_log = log_id(0, 1, 0);
        let error = StorageError::write_log_entry(membership_log, source);
        flush.io_completed(Err(failure));

        if let Some(duration) = hold_vote {
            let got = TypeConfig::timeout(duration, &mut init_rx).await;
            assert!(
                got.is_err(),
                "initialize() returned while the vote save was held: {:?}",
                got
            );
        }
        Err(RaftError::Fatal(Fatal::StorageError(error)))
    };

    tracing::info!("--- let node 1 save its term-1 vote and check the initialize reply");
    {
        vote_save.release.send(()).expect("the vote write is waiting");

        let got = TypeConfig::timeout(WAIT_TIMEOUT, init_rx).await??;
        assert_eq!(expected, got);
    }

    tracing::info!("--- confirm node 1 stopped before committing its term-1 vote");
    {
        let expected_vote = Some(Vote::new(1, 1));
        let persisted_vote = vote_reader.read_vote().await?;
        assert_eq!(expected_vote, persisted_vote);
    }

    Ok(())
}

/// With its peers unreachable, a node still gets `Ok` from `initialize()`: the local flush of log 0
/// is enough, and no election quorum is needed.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn initialize_needs_no_election_quorum() -> anyhow::Result<()> {
    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;
    router.new_raft_node(1).await?;
    let n1 = router.get_raft_handle(&1)?;

    tracing::info!("--- initialize node 1 with voters 2 and 3, which never start");
    {
        TypeConfig::timeout(WAIT_TIMEOUT, n1.initialize(btreeset! {1, 2, 3})).await??;
    }

    tracing::info!("--- node 1 campaigns, but it cannot win or commit log 0");
    {
        n1.wait(timeout()).state(ServerState::Candidate, "node 1 campaigns").await?;

        let metrics = n1.metrics().borrow_watched().clone();
        assert_eq!(None, metrics.current_leader);
        assert_eq!(None, metrics.last_applied);
    }

    Ok(())
}

/// Releasing the vote in the same turn as the log error reproduces #2602 on `rt-sim` with seed 0.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn initialize_reports_log_flush_error_when_vote_completes_immediately() -> anyhow::Result<()> {
    check_membership_flush_failure(None).await
}
