use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::LogState;
use openraft::OptionalSend;
use openraft::ServerState;
use openraft::StorageError;
use openraft::alias::EntryOf;
use openraft::alias::LogIdOf;
use openraft::alias::MpscReceiverOf;
use openraft::alias::MpscSenderOf;
use openraft::alias::VoteOf;
use openraft::async_runtime::MpscReceiver;
use openraft::async_runtime::MpscSender;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::Fatal;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::IntoMemClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::MemLogStore;
use crate::fixtures::MemRaft;
use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// How long a test watches a write to show that it has not returned.
const PENDING: Duration = Duration::from_millis(500);

/// Where a [`HeldFlushLogStore`] sends the flush callbacks it holds; `None` passes them through.
type Hold = Arc<Mutex<Option<MpscSenderOf<TypeConfig, IOFlushed<TypeConfig>>>>>;

/// A log store that, once the test starts holding, hands the flush callback of each append to the
/// test instead of reporting the flush itself.
///
/// The held appends are readable at once, as `RaftLogStorage::append()` requires.
struct HeldFlushLogStore {
    inner: MemLogStore,
    hold: Hold,
}

impl RaftLogStorage<TypeConfig> for HeldFlushLogStore {
    type LogReader = MemLogStore;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        self.inner.get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.inner.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<TypeConfig>) -> Result<(), io::Error> {
        self.inner.save_vote(vote).await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let hold = self.hold.lock().unwrap().clone();
        let Some(hold) = hold else {
            return self.inner.append(entries, callback).await;
        };
        self.inner.append(entries, IOFlushed::noop()).await?;
        hold.send(callback).await.expect("the test keeps the flush receiver");
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        self.inner.truncate_after(last_log_id).await
    }

    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        self.inner.purge(log_id).await
    }
}

/// Starts node 1 as a single-node leader, then holds the flush of every later append.
///
/// It returns the node, the receiver of the held flush callbacks, and the index of the last log
/// that node 1 flushed itself.
async fn held_leader() -> Result<(MemRaft, MpscReceiverOf<TypeConfig, IOFlushed<TypeConfig>>, u64)> {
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
    let hold = Hold::default();
    let log_store = HeldFlushLogStore {
        inner: log_store,
        hold: hold.clone(),
    };
    let n1 = MemRaft::new(1, config, router, log_store, sm).await?;

    n1.initialize(btreeset! {1}).await?;
    let metrics = n1.wait(timeout()).state(ServerState::Leader, "node 1 leads").await?;
    let last_index = metrics.last_log_index.unwrap();
    n1.wait(timeout()).applied_index(Some(last_index), "node 1 applies its blank log").await?;

    let (tx, rx) = TypeConfig::mpsc(16);
    *hold.lock().unwrap() = Some(tx);
    Ok((n1, rx, last_index))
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
        let flush = TypeConfig::timeout(WAIT_TIMEOUT, flushes.recv()).await?.unwrap();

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
            held.push(TypeConfig::timeout(WAIT_TIMEOUT, flushes.recv()).await?.unwrap());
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
        let flush = TypeConfig::timeout(WAIT_TIMEOUT, flushes.recv()).await?.unwrap();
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
        TypeConfig::timeout(WAIT_TIMEOUT, flushes.recv()).await?.unwrap()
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
