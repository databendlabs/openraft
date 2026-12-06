use std::io;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::ServerState;
use openraft::StorageError;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::Fatal;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::IntoMemClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::HeldFlushLogStore;
use crate::fixtures::HeldFlushes;
use crate::fixtures::Hold;
use crate::fixtures::MemRaft;
use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// How long a test watches a write to show that it has not returned.
const PENDING: Duration = Duration::from_millis(500);

/// Starts node 1 as a single-node leader, then holds the flush of every later append.
///
/// It returns the node, the test's end of its log store, and the index of the last log that node 1
/// flushed itself.
async fn held_leader() -> Result<(MemRaft, HeldFlushes, u64)> {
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
    let (log_store, flushes) = HeldFlushLogStore::new(log_store, Hold::Nothing);
    let n1 = MemRaft::new(1, config, router, log_store, sm).await?;

    n1.initialize(btreeset! {1}).await?;
    let metrics = n1.wait(timeout()).state(ServerState::Leader, "node 1 leads").await?;
    let last_index = metrics.last_log_index.unwrap();
    n1.wait(timeout()).applied_index(Some(last_index), "node 1 applies its blank log").await?;

    flushes.hold(Hold::Every);
    Ok((n1, flushes, last_index))
}

/// A flush reported after RaftCore went idle wakes it: with no other event to wake it, the write
/// commits only once the test reports the held flush.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn reported_flush_wakes_an_idle_leader() -> Result<()> {
    let (n1, mut flushes, last_index) = held_leader().await?;

    tracing::info!(
        last_index,
        "--- write one log; its flush is held, so the write does not return"
    );
    let (mut write, flush) = {
        let n = n1.clone();
        let mut write = TypeConfig::spawn(async move { n.client_write(ClientRequest::make_request("foo", 1)).await });
        let flush = flushes.next().await?;

        let got = TypeConfig::timeout(PENDING, &mut write).await;
        assert!(got.is_err(), "the write returned before its flush: {:?}", got);
        (write, flush)
    };

    tracing::info!(last_index, "--- report the flush: the write commits and is applied");
    {
        flush.io_completed(Ok(()));

        let response = TypeConfig::timeout(WAIT_TIMEOUT, &mut write).await???;
        assert_eq!(last_index + 1, response.log_id.index());
        n1.wait(timeout()).applied_index(Some(last_index + 1), "node 1 applies the write").await?;
    }

    n1.shutdown().await?;
    Ok(())
}

/// Two flushes reported back to back, the newer first, commit both writes: the newer flush covers
/// the older, and the older one, reported last, moves nothing back.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn older_flush_reported_last_keeps_the_newer_progress() -> Result<()> {
    let (n1, mut flushes, last_index) = held_leader().await?;

    tracing::info!(last_index, "--- write two logs in two appends and hold both flushes");
    let (writes, older, newer) = {
        let mut writes = Vec::new();
        let mut held = Vec::new();
        for serial in 1..=2 {
            let n = n1.clone();
            let write =
                TypeConfig::spawn(async move { n.client_write(ClientRequest::make_request("foo", serial)).await });
            writes.push(write);
            held.push(flushes.next().await?);
        }
        let newer = held.pop().unwrap();
        let older = held.pop().unwrap();
        (writes, older, newer)
    };

    tracing::info!(
        last_index,
        "--- report the newer flush, then the older one: both writes commit"
    );
    {
        newer.io_completed(Ok(()));
        older.io_completed(Ok(()));

        for (i, write) in writes.into_iter().enumerate() {
            let response = TypeConfig::timeout(WAIT_TIMEOUT, write).await???;
            assert_eq!(last_index + 1 + i as u64, response.log_id.index());
        }
        n1.wait(timeout()).applied_index(Some(last_index + 2), "node 1 applies both writes").await?;
    }

    tracing::info!(last_index, "--- node 1 still serves writes");
    {
        let n = n1.clone();
        let write = TypeConfig::spawn(async move { n.client_write(ClientRequest::make_request("foo", 3)).await });
        let flush = flushes.next().await?;
        flush.io_completed(Ok(()));

        let response = TypeConfig::timeout(WAIT_TIMEOUT, write).await???;
        assert_eq!(last_index + 3, response.log_id.index());
    }

    n1.shutdown().await?;
    Ok(())
}

/// A failed flush reported after RaftCore went idle stops it with that storage error.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn failed_flush_stops_an_idle_leader() -> Result<()> {
    let (n1, mut flushes, last_index) = held_leader().await?;

    tracing::info!(last_index, "--- write one log and hold its flush");
    let flush = {
        let n = n1.clone();
        TypeConfig::spawn(async move { n.client_write(ClientRequest::make_request("foo", 1)).await });
        flushes.next().await?
    };

    tracing::info!(last_index, "--- fail the flush: RaftCore stops with its storage error");
    {
        let failure = io::Error::other("injected flush failure");
        let source = TypeConfig::err_from_error(&failure);
        let term = n1.metrics().borrow_watched().current_term;
        let expected = StorageError::write_log_entry(log_id(term, 1, last_index + 1), source);
        flush.io_completed(Err(failure));

        let metrics = n1.wait(timeout()).state(ServerState::Shutdown, "RaftCore stops").await?;
        assert_eq!(Err(Fatal::StorageError(expected)), metrics.running_state);
    }

    Ok(())
}
