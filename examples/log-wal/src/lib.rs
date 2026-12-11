//! Provide a write-ahead-log backed log storage implementation for examples.
//!
//! [`WalLogStore`] stores Raft log entries in [`raft_log`], a write-ahead log
//! written for the access pattern a Raft log has: append at the tail, truncate
//! a suffix, purge a prefix. Records go into chunk files in write order, and
//! the store keeps the log id, vote, committed id and purged id that openraft
//! asks for in the same stream.

#![deny(unused_crate_dependencies)]
#![deny(unused_qualifications)]

use std::fmt::Debug;
use std::fs;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::sync::Arc;

use openraft::LogIdOptionExt;
use openraft::LogState;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::RaftTypeConfig;
use openraft::alias::EntryOf;
use openraft::alias::LogIdOf;
use openraft::alias::VoteOf;
use openraft::entry::RaftEntry;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use raft_log::Config;
use raft_log::FlushMetrics;
use raft_log::RaftLog;
use raft_log::api::raft_log_writer::RaftLogWriter;
use tokio::sync::RwLock;
use tokio::sync::oneshot;

#[cfg(test)]
mod test;

mod callback;
mod codec;
mod flush_observer;
mod types;

pub use callback::Callback;
pub use codec::MsgPack;
pub use codec::MsgPackVote;
pub use flush_observer::FlushObserver;
pub use types::WalTypes;

/// A [`raft_log`]-backed implementation of [`RaftLogStorage`].
///
/// Every clone shares one [`RaftLog`] behind an async `RwLock`. openraft reads
/// entries through the clone that [`RaftLogStorage::get_log_reader`] returns,
/// so a read for replication takes the shared lock and runs while other reads
/// run. Only the writing methods take the lock exclusively.
#[derive(Debug, Clone)]
pub struct WalLogStore<C>
where
    C: RaftTypeConfig,
    EntryOf<C>: Clone,
{
    inner: Arc<RwLock<RaftLog<WalTypes<C>>>>,
    flush_observer: Option<FlushObserver>,
}

impl<C> WalLogStore<C>
where
    C: RaftTypeConfig,
    EntryOf<C>: Clone,
{
    /// Open the log in `dir`, creating `dir` and the log in it when they do
    /// not exist yet.
    pub fn open(dir: impl ToString) -> Result<Self, io::Error> {
        let config = Config::new(dir);
        Self::open_with_config(config)
    }

    /// Open the log with a caller-built [`Config`], which sets the directory,
    /// the chunk size limits, the payload cache size and the flush worker's
    /// wait for more writes before a sync, `wal.flush_batch_wait`.
    pub fn open_with_config(config: Config) -> Result<Self, io::Error> {
        // `raft_log` creates the lock file in this directory but not the
        // directory itself, so a first start on a fresh path fails without
        // this.
        fs::create_dir_all(&config.wal.dir)?;

        let raft_log = RaftLog::open(Arc::new(config))?;

        Ok(Self {
            inner: Arc::new(RwLock::new(raft_log)),
            flush_observer: None,
        })
    }

    /// Tell `observer` when the flush of each later append through this store, or through a clone
    /// made from it afterward, finishes; see [`FlushObserver`].
    pub fn with_flush_observer(mut self, observer: FlushObserver) -> Self {
        self.flush_observer = Some(observer);
        self
    }

    /// Return the flush worker's metrics since the log was opened: how many batches it wrote and
    /// synced, and how long requests waited in its queue and batches took to write and sync.
    pub async fn flush_metrics(&self) -> FlushMetrics {
        let log = self.inner.read().await;
        log.stat().flush_metrics
    }
}

impl<C> RaftLogReader<C> for WalLogStore<C>
where
    C: RaftTypeConfig,
    EntryOf<C>: Clone,
{
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<EntryOf<C>>, io::Error> {
        let log = self.inner.read().await;

        let last_index = log.log_state().last().map(|log_id| log_id.0.index);
        let Some((start, end)) = range_boundary(range, last_index)? else {
            return Ok(vec![]);
        };

        let entries = log
            .read(start, end)
            .map(|res| res.map(|(_log_id, payload)| payload.0))
            .collect::<Result<Vec<_>, io::Error>>()?;

        Ok(entries)
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, io::Error> {
        let log = self.inner.read().await;
        let vote = log.log_state().vote().map(|vote| vote.0.clone());

        Ok(vote)
    }
}

impl<C> RaftLogStorage<C> for WalLogStore<C>
where
    C: RaftTypeConfig,
    EntryOf<C>: Clone,
{
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error> {
        let log = self.inner.read().await;
        let state = log.log_state();

        // `raft_log` advances `last` to the purged log id when a purge removes
        // every entry, so `last` never falls behind `purged` and needs no
        // fallback here.
        Ok(LogState {
            last_purged_log_id: state.purged().map(|log_id| log_id.0.clone()),
            last_log_id: state.last().map(|log_id| log_id.0.clone()),
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<C>) -> Result<(), io::Error> {
        let (tx, rx) = oneshot::channel();

        {
            let mut log = self.inner.write().await;

            log.save_vote(MsgPackVote(vote.clone()))?;
            log.flush(true, Some(Callback::Oneshot(tx)))?;
        }

        // A vote decides an election, so it must reach disk before this method
        // returns. The lock is released above so the fsync does not block other
        // access to the log.
        let flush_res = rx.await.map_err(io::Error::other)?;
        flush_res?;

        Ok(())
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        let Some(committed) = committed else {
            return Ok(());
        };

        let mut log = self.inner.write().await;
        log.commit(MsgPack(committed))?;

        // No flush is requested here, so this is the best-effort marker that
        // the "Durability" section of `RaftLogStorage::save_committed`
        // describes. openraft submits entries to the state machine only after
        // this method returns, so waiting for an fsync here would delay every
        // apply. The record waits in the write buffer and reaches disk with
        // the next flush, such as that of the next `append`, `save_vote` or
        // `purge`, or the write and sync that `raft_log` runs when the last
        // clone of this store is dropped. `raft_log` writes records in order
        // and, after a crash, recovers only an unbroken prefix of them, so the
        // marker never survives without the entries it covers.
        //
        // A crash before that flush keeps the older marker on disk, and
        // startup then re-applies fewer entries, not more: `StorageHelper`
        // re-applies logs only through the marker that `read_committed`
        // returns. For example, a transient state machine has a snapshot
        // through 10, this store has the marker at 10 on disk and logs through
        // 11, `save_committed(11)` returns, entry 11 is applied, and the
        // process crashes before the next flush. Startup recovers the state
        // machine only through 10, and entry 11 is applied again only after
        // this node learns the cluster commit.
        Ok(())
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<C>>, io::Error> {
        let log = self.inner.read().await;
        let committed = log.log_state().committed().map(|log_id| log_id.0.clone());

        Ok(committed)
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> Result<(), io::Error>
    where I: IntoIterator<Item = EntryOf<C>> + OptionalSend {
        let mut indexes: Option<(u64, u64)> = None;
        let entries = entries.into_iter().map(|entry| {
            let log_id = entry.log_id();
            let index = log_id.index;
            indexes = Some((indexes.map_or(index, |(first, _)| first), index));
            (MsgPack(log_id), MsgPack(entry))
        });

        let mut log = self.inner.write().await;

        log.append(entries)?;
        let callback = match (&self.flush_observer, indexes) {
            (Some(observer), Some((first, last))) => Callback::Observed {
                callback,
                first,
                last,
                observer: observer.clone(),
            },
            _ => Callback::IOFlushed(callback),
        };
        log.flush(true, Some(callback))?;

        // The flush runs on the `raft_log` worker thread, which calls the
        // callback when the entries are on disk.
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        let mut log = self.inner.write().await;

        // The kept index and the last stored index are compared as they are,
        // inclusive, so a request that keeps the entry at `u64::MAX` needs no
        // successor.
        let curr_last = log.log_state().last().map(|log_id| log_id.0.index);
        let truncate_at = match (last_log_id.index(), curr_last) {
            // The log holds no entry and none was purged.
            (_, None) => None,
            // Nothing is kept, so every entry goes.
            (None, Some(_)) => Some(0),
            // `keep < last <= u64::MAX`, so `keep + 1` cannot overflow.
            (Some(keep), Some(last)) if keep < last => Some(keep + 1),
            // The log ends at or before the kept entry.
            (Some(_), Some(_)) => None,
        };

        let Some(truncate_at) = truncate_at else {
            tracing::debug!("log-wal: nothing to truncate after {:?}", last_log_id);
            return Ok(());
        };

        log.truncate(truncate_at)?;

        // Truncation needs no flush. A crash before the record reaches disk
        // leaves the conflicting entries in place, and openraft truncates them
        // again after the restart.
        Ok(())
    }

    async fn purge(&mut self, log_id: LogIdOf<C>) -> Result<(), io::Error> {
        let mut log = self.inner.write().await;

        // The requested and the purged index are compared as they are,
        // inclusive, so the check needs no successor.
        let curr_purged = log.log_state().purged().map(|log_id| log_id.0.clone());
        let already_purged = match curr_purged.index() {
            None => false,
            Some(purged) => log_id.index <= purged,
        };
        if already_purged {
            tracing::debug!("log-wal: already purged up to {:?}", curr_purged);
            return Ok(());
        }

        // `raft_log` applies a purge by splitting its entry map at the index
        // after `log_id`, which overflows at `u64::MAX`: a debug build panics,
        // and a release build wraps to 0 and keeps every entry.
        if log_id.index == u64::MAX {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "log-wal: raft_log cannot purge the entry at index u64::MAX",
            ));
        }

        log.purge(MsgPack(log_id))?;

        // Losing the purge record itself costs nothing: openraft purges again
        // after the restart. The fsync is asked for on behalf of the chunk
        // files. `raft_log` unlinks a purged chunk only after a `flush(true, _)`
        // has put the covering purge record on disk, so without this call the
        // freed space waits for the next `append`. The flush is queued, not
        // awaited, so this method does not block on the fsync.
        log.flush(true, None)?;

        Ok(())
    }
}

/// Convert a range of log indexes into the `[start, end)` pair `raft_log` reads,
/// or `None` when the range holds no stored index.
///
/// `last_index` is the index of the last log id in `raft_log`'s state: the
/// last stored entry, or the purged one when a purge left no entry, so no
/// entry is stored above it. The range is cut at it before its end becomes
/// exclusive, so a range that ends at `u64::MAX`, such as `0..=u64::MAX`,
/// reads the stored entries instead of overflowing.
///
/// An exclusive end cannot go past `u64::MAX`, so `raft_log` cannot read an
/// entry stored at index `u64::MAX`. A range that includes such an entry gets
/// an error instead of a result without it.
fn range_boundary<RB>(range: RB, last_index: Option<u64>) -> Result<Option<(u64, u64)>, io::Error>
where RB: RangeBounds<u64> {
    let start = match range.start_bound() {
        Bound::Included(&n) => Some(n),
        Bound::Excluded(&n) => n.checked_add(1),
        Bound::Unbounded => Some(0),
    };

    // The last index to read, inclusive.
    let last = match range.end_bound() {
        Bound::Included(&n) => Some(n),
        Bound::Excluded(&n) => n.checked_sub(1),
        Bound::Unbounded => Some(u64::MAX),
    };

    // `start` or `last` is `None` when the range starts after `u64::MAX` or
    // ends before 0. `last_index` is `None` when the log holds no entry and
    // none was purged.
    let (Some(start), Some(last), Some(last_index)) = (start, last, last_index) else {
        return Ok(None);
    };

    let last = last.min(last_index);
    if start > last {
        return Ok(None);
    }

    let end = last.checked_add(1).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "log-wal: raft_log cannot read the entry at index u64::MAX",
        )
    })?;

    Ok(Some((start, end)))
}
