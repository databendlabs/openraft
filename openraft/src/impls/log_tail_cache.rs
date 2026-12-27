mod reader;
mod stats;
mod tail;

use std::fmt::Debug;
use std::io;
use std::ops::RangeBounds;
use std::ops::RangeInclusive;
use std::sync::Arc;

use futures_util::Stream;
use openraft_macros::since;

pub use self::reader::LogTailCacheReader;
pub use self::stats::LogTailCacheStats;
use self::tail::Tail;
use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::storage::IOFlushed;
use crate::storage::LeaderBoundedStreamResult;
use crate::storage::LogState;
use crate::storage::RaftLogReader;
use crate::storage::RaftLogStorage;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LeaderIdOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::VoteOf;

/// A [`RaftLogStorage`] decorator that caches a bounded suffix of decoded entries.
///
/// Pass this instead of the original store to [`Raft::new`](crate::Raft::new):
///
/// ```ignore
/// let log = openraft::impls::LogTailCache::new(my_store, 256);
/// let raft = Raft::new(id, config, network, log, state_machine).await?;
/// ```
///
/// Its readers serve whole cached ranges to replication, apply, and ordinary entry streams.
/// On a miss, they forward the whole request to the inner reader, preserving its limits and
/// streaming behavior. A hit on a limited read can return the full range even if the inner
/// reader would return a prefix. Vote reads, leader-bounded streams, and startup log ID
/// lookups always go to the inner reader.
///
/// The cache starts empty. It retains clones of appended entries, so the store must read back
/// equivalent entries. Use one wrapper as the only writer to the log, including when the store
/// has other handles. Reads bypass the cache during a log write. A failed or cancelled write
/// discards the cached entries. The inner store still controls read visibility and durability;
/// the wrapper forwards flush callbacks unchanged.
#[since(version = "0.10.3")]
#[derive(Debug)]
pub struct LogTailCache<C, S>
where C: RaftTypeConfig
{
    log: LogTailCacheReader<C, S>,
}

impl<C, S> LogTailCache<C, S>
where
    C: RaftTypeConfig,
    S: RaftLogStorage<C>,
{
    /// Wrap `store` with a cache of up to `capacity` entries, not bytes. Zero disables caching.
    #[since(version = "0.10.3")]
    pub fn new(store: S, capacity: usize) -> Self
    where EntryOf<C>: Clone {
        Self {
            log: LogTailCacheReader {
                inner: store,
                tail: (capacity != 0).then(|| Arc::new(Tail::new(capacity))),
            },
        }
    }
}

impl<C, S> RaftLogStorage<C> for LogTailCache<C, S>
where
    C: RaftTypeConfig,
    S: RaftLogStorage<C>,
    EntryOf<C>: Clone,
{
    type LogReader = LogTailCacheReader<C, S::LogReader>;

    async fn get_log_state(&mut self) -> io::Result<LogState<C>> {
        self.log.inner.get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        let inner = self.log.inner.get_log_reader().await;
        LogTailCacheReader {
            inner,
            tail: self.log.tail.clone(),
        }
    }

    async fn save_vote(&mut self, vote: &VoteOf<C>) -> io::Result<()> {
        self.log.inner.save_vote(vote).await
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<C>>) -> io::Result<()> {
        self.log.inner.save_committed(committed).await
    }

    async fn read_committed(&mut self) -> io::Result<Option<LogIdOf<C>>> {
        self.log.inner.read_committed().await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> io::Result<()>
    where
        I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let Some(tail) = &self.log.tail else {
            return self.log.inner.append(entries, callback).await;
        };

        let mut cached = tail.take_entries();
        let entries = entries.into_iter();
        // A known lower bound lets us avoid cloning entries that cannot fit in the final tail.
        let mut skip = entries.size_hint().0.saturating_sub(tail.capacity);
        let entries = entries.inspect(|entry| {
            while cached.back().is_some_and(|last| last.index() >= entry.index()) {
                cached.pop_back();
            }
            if skip != 0 {
                skip -= 1;
                return;
            }
            if cached.back().is_some_and(|last| last.index().checked_add(1) != Some(entry.index())) {
                cached.clear();
            }
            if cached.len() == tail.capacity {
                cached.pop_front();
            }
            cached.push_back(entry.clone());
        });
        self.log.inner.append(entries, callback).await?;
        tail.publish(cached);
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<C>>) -> io::Result<()> {
        let cached = self.log.tail.as_ref().map(|tail| (tail, tail.take_entries()));
        let last = last_log_id.as_ref().map(|log_id| log_id.index());
        self.log.inner.truncate_after(last_log_id).await?;
        if let Some((tail, mut cached)) = cached {
            while cached.back().is_some_and(|entry| last.is_none_or(|last| entry.index() > last)) {
                cached.pop_back();
            }
            tail.publish(cached);
        }
        Ok(())
    }

    async fn purge(&mut self, log_id: LogIdOf<C>) -> io::Result<()> {
        let cached = self.log.tail.as_ref().map(|tail| (tail, tail.take_entries()));
        let last = log_id.index();
        self.log.inner.purge(log_id).await?;
        if let Some((tail, mut cached)) = cached {
            while cached.front().is_some_and(|entry| entry.index() <= last) {
                cached.pop_front();
            }
            tail.publish(cached);
        }
        Ok(())
    }
}

impl<C, S> RaftLogReader<C> for LogTailCache<C, S>
where
    C: RaftTypeConfig,
    S: RaftLogReader<C>,
    EntryOf<C>: Clone,
{
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> io::Result<Vec<EntryOf<C>>>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        self.log.try_get_log_entries(range).await
    }

    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> io::Result<Vec<EntryOf<C>>> {
        self.log.limited_get_log_entries(start, end).await
    }

    async fn entries_stream<RB>(&mut self, range: RB) -> impl Stream<Item = io::Result<EntryOf<C>>> + OptionalSend
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        self.log.entries_stream(range).await
    }

    async fn leader_bounded_stream<RB>(
        &mut self,
        leader: LeaderIdOf<C>,
        range: RB,
    ) -> impl Stream<Item = LeaderBoundedStreamResult<C>> + OptionalSend
    where
        RB: RangeBounds<u64> + Clone + Debug + OptionalSend,
    {
        self.log.leader_bounded_stream(leader, range).await
    }

    async fn read_vote(&mut self) -> io::Result<Option<VoteOf<C>>> {
        self.log.read_vote().await
    }

    async fn get_key_log_ids(&mut self, range: RangeInclusive<LogIdOf<C>>) -> io::Result<Vec<LogIdOf<C>>> {
        self.log.get_key_log_ids(range).await
    }
}

#[cfg(test)]
mod log_tail_cache_test;
