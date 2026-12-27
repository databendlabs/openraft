mod append;
mod stats;

use std::collections::VecDeque;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::sync::RwLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

use openraft_macros::since;

pub use self::append::LogTailCacheAppend;
pub use self::stats::LogTailCacheStats;
use crate::RaftTypeConfig;
use crate::type_config::alias::EntryOf;

/// An optional cache for a contiguous suffix of decoded log entries.
///
/// Share one cache between a log store and its readers. A hit clones the whole requested
/// range; a miss requires one read of the whole range from the store. Never join cached
/// entries with a separate read of the store: a concurrent write could mix log histories.
///
/// Use [`Self::append`], [`Self::truncate_from`], and [`Self::purge_through`] to publish every
/// change to the store's readable log. Each runs the store's synchronous write under the cache
/// write lock, then updates the cache. Reads that find the lock held miss without waiting. The
/// store must still provide an atomic fallback read and meet its own durability guarantees.
/// The cache does not persist entries or complete flush callbacks.
///
/// See [`RaftLogStorage`](crate::storage::RaftLogStorage) for the underlying storage contracts.
///
/// ```
/// # #[cfg(feature = "tokio-rt")]
/// # {
/// use openraft::impls::LogTailCache;
/// use openraft::testing::blank_ent;
///
/// openraft::declare_raft_types!(Types);
/// let cache = LogTailCache::<Types>::new(256);
/// let mut log = Vec::new();
/// let entry = blank_ent::<Types>(1, 1, 0);
/// let stored = entry.clone();
/// let mut staged = cache.stage_append();
/// staged.push(entry);
/// cache.append(staged, || {
///     log.push(stored);
///     Ok(())
/// })?;
///
/// let entries = cache.try_get(&(0..1)).unwrap_or_else(|| log[0..1].to_vec());
/// assert_eq!(0, entries[0].index());
/// # }
/// # Ok::<(), std::io::Error>(())
/// ```
#[since(version = "0.10.3")]
#[derive(Debug)]
pub struct LogTailCache<C>
where C: RaftTypeConfig
{
    capacity: usize,
    clone_entry: fn(&EntryOf<C>) -> EntryOf<C>,
    entries: RwLock<VecDeque<EntryOf<C>>>,
    try_get: ReadCounts,
    limited_get: ReadCounts,
}

impl<C> LogTailCache<C>
where C: RaftTypeConfig
{
    /// Start with an empty cache of up to `capacity` entries, not bytes. Zero retains nothing.
    #[since(version = "0.10.3")]
    pub fn new(capacity: usize) -> Self
    where EntryOf<C>: Clone {
        Self {
            capacity,
            clone_entry: Clone::clone,
            entries: RwLock::default(),
            try_get: ReadCounts::default(),
            limited_get: ReadCounts::default(),
        }
    }

    /// Prepare a bounded staging buffer for the decoded entries of one store append.
    #[since(version = "0.10.3")]
    pub fn stage_append(&self) -> LogTailCacheAppend<C> {
        LogTailCacheAppend::new(self.capacity)
    }

    /// Publish the store's append and cache its staged suffix on success.
    ///
    /// Stage each entry of this append in write order. `write` makes those same entries
    /// readable from the store; a store encoding must preserve the entries across a round trip.
    /// On error the cache is cleared, since the store may have changed. Do not call other cache
    /// write methods from `write`.
    #[since(version = "0.10.3")]
    pub fn append<T, F>(&self, staged: LogTailCacheAppend<C>, write: F) -> io::Result<T>
    where F: FnOnce() -> io::Result<T> {
        self.write(write, |entries| {
            if let Some(first) = staged.first_written {
                truncate_from::<C>(entries, first);
            }
            for entry in staged.entries {
                push_entry::<C>(entries, self.capacity, entry);
            }
        })
    }

    /// Publish the store's truncation and remove cached entries at or after `first`.
    ///
    /// As in [`Self::append`], the cache is cleared on write error.
    #[since(version = "0.10.3")]
    pub fn truncate_from<T, F>(&self, first: u64, write: F) -> io::Result<T>
    where F: FnOnce() -> io::Result<T> {
        self.write(write, |entries| truncate_from::<C>(entries, first))
    }

    /// Publish the store's purge boundary and remove cached entries at or before `last`.
    ///
    /// As in [`Self::append`], the cache is cleared on write error.
    #[since(version = "0.10.3")]
    pub fn purge_through<T, F>(&self, last: u64, write: F) -> io::Result<T>
    where F: FnOnce() -> io::Result<T> {
        self.write(write, |entries| {
            while entries.front().is_some_and(|entry| entry.index() <= last) {
                entries.pop_front();
            }
        })
    }

    fn write<T, F, U>(&self, write: F, update: U) -> io::Result<T>
    where
        F: FnOnce() -> io::Result<T>,
        U: FnOnce(&mut VecDeque<EntryOf<C>>),
    {
        let mut entries = self.entries.write().unwrap();
        match write() {
            Ok(value) => {
                update(&mut entries);
                Ok(value)
            }
            Err(error) => {
                entries.clear();
                Err(error)
            }
        }
    }

    /// Try to serve a bounded, nonempty range in full for a `try_get_log_entries()` call.
    ///
    /// An incomplete cache or a contended lock returns `None`. The caller must then read the
    /// entire range from the store.
    #[since(version = "0.10.3")]
    pub fn try_get<RB>(&self, range: &RB) -> Option<Vec<EntryOf<C>>>
    where RB: RangeBounds<u64> {
        self.try_get.record(self.get(range))
    }

    /// Try to serve `[start, end)` in full for a `limited_get_log_entries()` call.
    ///
    /// As in [`Self::try_get`], a miss requires a read of the entire range from the store.
    #[since(version = "0.10.3")]
    pub fn limited_get(&self, start: u64, end: u64) -> Option<Vec<EntryOf<C>>> {
        self.limited_get.record(self.get(&(start..end)))
    }

    fn get<RB>(&self, range: &RB) -> Option<Vec<EntryOf<C>>>
    where RB: RangeBounds<u64> {
        let first = match range.start_bound() {
            Bound::Included(index) => *index,
            Bound::Excluded(index) => index.checked_add(1)?,
            Bound::Unbounded => return None,
        };
        let last = match range.end_bound() {
            Bound::Included(index) => *index,
            Bound::Excluded(index) => index.checked_sub(1)?,
            Bound::Unbounded => return None,
        };

        let entries = self.entries.try_read().ok()?;
        let base = entries.front()?.index();
        let start = usize::try_from(first.checked_sub(base)?).ok()?;
        let end = usize::try_from(last.checked_sub(base)?).ok()?;
        if start > end || end >= entries.len() {
            return None;
        }
        Some(entries.range(start..=end).map(self.clone_entry).collect())
    }

    /// Return cumulative counts of range reads attempted through this cache.
    #[since(version = "0.10.3")]
    pub fn stats(&self) -> LogTailCacheStats {
        LogTailCacheStats {
            try_get_hits: self.try_get.hits.load(Relaxed),
            try_get_misses: self.try_get.misses.load(Relaxed),
            limited_get_hits: self.limited_get.hits.load(Relaxed),
            limited_get_misses: self.limited_get.misses.load(Relaxed),
        }
    }
}

fn truncate_from<C>(entries: &mut VecDeque<EntryOf<C>>, first: u64)
where C: RaftTypeConfig {
    while entries.back().is_some_and(|entry| entry.index() >= first) {
        entries.pop_back();
    }
}

fn push_entry<C>(entries: &mut VecDeque<EntryOf<C>>, capacity: usize, entry: EntryOf<C>)
where C: RaftTypeConfig {
    if capacity == 0 {
        return;
    }
    if entries.back().is_some_and(|last| last.index().checked_add(1) != Some(entry.index())) {
        entries.clear();
    }
    if entries.len() == capacity {
        entries.pop_front();
    }
    entries.push_back(entry);
}

#[derive(Debug, Default)]
struct ReadCounts {
    hits: AtomicU64,
    misses: AtomicU64,
}

impl ReadCounts {
    fn record<T>(&self, cached: Option<T>) -> Option<T> {
        let counter = if cached.is_some() { &self.hits } else { &self.misses };
        counter.fetch_add(1, Relaxed);
        cached
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::ops::Bound;

    use super::LogTailCache;
    use crate::engine::testing::UTConfig;
    use crate::testing::blank_ent;

    #[test]
    fn retains_only_a_bounded_contiguous_suffix() {
        let cache = LogTailCache::<UTConfig>::new(3);

        tracing::info!(capacity = 3, "stage an append larger than the cache");
        {
            let mut staged = cache.stage_append();
            for index in 1..=6 {
                staged.push(blank_ent::<UTConfig>(1, 1, index));
                assert!(staged.entries.len() <= 3);
            }
            cache.append(staged, || Ok(())).unwrap();
            let entries = cache.try_get(&(4..=6)).unwrap();
            assert_eq!(vec![4, 5, 6], entries.iter().map(|e| e.index()).collect::<Vec<_>>());
            assert!(cache.limited_get(3, 6).is_none());
        }

        tracing::info!(first = 8, "start a new cached suffix rather than span a gap");
        {
            let mut staged = cache.stage_append();
            staged.push(blank_ent::<UTConfig>(1, 1, 8));
            cache.append(staged, || Ok(())).unwrap();
            assert!(cache.try_get(&(6..=8)).is_none());
            assert!(cache.try_get(&(6..=6)).is_none());
            assert_eq!(8, cache.limited_get(8, 9).unwrap()[0].index());
        }
    }

    #[test]
    fn overwrites_and_invalidates_persisted_ranges() {
        let cache = LogTailCache::<UTConfig>::new(3);
        let mut staged = cache.stage_append();
        for index in 7..=9 {
            staged.push(blank_ent::<UTConfig>(1, 1, index));
        }
        cache.append(staged, || Ok(())).unwrap();

        tracing::info!(first = 7, last = 10, "overwrite old entries with a new term");
        {
            let mut staged = cache.stage_append();
            for index in 7..=10 {
                staged.push(blank_ent::<UTConfig>(2, 1, index));
            }
            cache.append(staged, || Ok(())).unwrap();
            let entries = cache.try_get(&(8..=10)).unwrap();
            assert_eq!(blank_ent::<UTConfig>(2, 1, 9), entries[1]);
            assert!(cache.try_get(&(7..=8)).is_none());
        }

        tracing::info!(first = 10, through = 8, "truncate a suffix and purge a prefix");
        {
            cache.truncate_from(10, || Ok(())).unwrap();
            cache.purge_through(8, || Ok(())).unwrap();
            assert!(cache.try_get(&(8..=9)).is_none());
            assert!(cache.try_get(&(9..=10)).is_none());
            assert_eq!(blank_ent::<UTConfig>(2, 1, 9), cache.limited_get(9, 10).unwrap()[0]);
        }

        tracing::info!(first = 9, "clear the cache when an attempted write fails");
        {
            let error = cache.truncate_from(9, || Err::<(), _>(io::Error::other("write failed"))).unwrap_err();
            assert_eq!("write failed", error.to_string());
            assert!(cache.limited_get(9, 10).is_none());
        }
    }

    #[test]
    fn handles_zero_capacity_and_index_boundaries() {
        tracing::info!("zero capacity still runs the store write");
        {
            let cache = LogTailCache::<UTConfig>::new(0);
            let mut staged = cache.stage_append();
            staged.push(blank_ent::<UTConfig>(1, 1, 0));
            assert!(staged.entries.is_empty());
            assert_eq!(7, cache.append(staged, || Ok(7)).unwrap());
            assert!(cache.try_get(&(0..1)).is_none());
        }

        tracing::info!(index = u64::MAX, "serve the last representable index without overflow");
        {
            let cache = LogTailCache::<UTConfig>::new(2);
            let mut staged = cache.stage_append();
            staged.push(blank_ent::<UTConfig>(1, 1, u64::MAX));
            cache.append(staged, || Ok(())).unwrap();
            assert_eq!(u64::MAX, cache.try_get(&(u64::MAX..=u64::MAX)).unwrap()[0].index());
            assert!(cache.try_get(&(Bound::Excluded(u64::MAX), Bound::Included(u64::MAX))).is_none());
            assert!(cache.try_get(&(..=u64::MAX)).is_none());
            assert!(cache.limited_get(0, 0).is_none());
            cache.purge_through(u64::MAX, || Ok(())).unwrap();
            assert!(cache.try_get(&(u64::MAX..=u64::MAX)).is_none());
        }
    }
}
