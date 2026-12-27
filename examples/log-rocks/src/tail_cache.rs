use std::collections::VecDeque;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::sync::RwLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

use openraft::RaftTypeConfig;
use openraft::alias::EntryOf;

/// A decoded suffix shared by a RocksDB log store and all its readers.
#[derive(Debug)]
pub(crate) struct TailCache<C>
where C: RaftTypeConfig
{
    capacity: usize,
    clone_entry: fn(&EntryOf<C>) -> EntryOf<C>,
    entries: RwLock<VecDeque<EntryOf<C>>>,
    try_get: ReadCounts,
    limited_get: ReadCounts,
}

impl<C> TailCache<C>
where C: RaftTypeConfig
{
    pub(crate) fn new(capacity: usize) -> Self
    where EntryOf<C>: Clone {
        assert!(capacity > 0);
        Self {
            capacity,
            clone_entry: Clone::clone,
            entries: RwLock::default(),
            try_get: ReadCounts::default(),
            limited_get: ReadCounts::default(),
        }
    }

    pub(crate) fn push(&self, entries: &mut VecDeque<EntryOf<C>>, entry: EntryOf<C>) {
        if entries.back().is_some_and(|last| last.index().checked_add(1) != Some(entry.index())) {
            entries.clear();
        }
        if entries.len() == self.capacity {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    pub(crate) fn invalidate_from(&self, entries: &mut VecDeque<EntryOf<C>>, index: u64) {
        while entries.back().is_some_and(|entry| entry.index() >= index) {
            entries.pop_back();
        }
    }

    /// Keep a cache hit from overlapping the interval between the DB write and its cache update.
    /// A reader can still use a RocksDB snapshot during this interval. The flush runs later.
    pub(crate) fn write<W, U>(&self, write: W, update: U) -> io::Result<()>
    where
        W: FnOnce() -> io::Result<()>,
        U: FnOnce(&mut VecDeque<EntryOf<C>>),
    {
        let mut entries = self.entries.write().unwrap();
        let result = write();
        if result.is_ok() {
            update(&mut entries);
        } else {
            entries.clear();
        }
        result
    }

    pub(crate) fn try_get<RB>(&self, range: &RB) -> Option<Vec<EntryOf<C>>>
    where RB: RangeBounds<u64> {
        self.try_get.record(self.get(range))
    }

    pub(crate) fn limited_get(&self, start: u64, end: u64) -> Option<Vec<EntryOf<C>>> {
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

    pub(crate) fn stats(&self) -> TailCacheStats {
        TailCacheStats {
            try_get_hits: self.try_get.hits.load(Relaxed),
            try_get_misses: self.try_get.misses.load(Relaxed),
            limited_get_hits: self.limited_get.hits.load(Relaxed),
            limited_get_misses: self.limited_get.misses.load(Relaxed),
        }
    }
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

/// Cumulative range reads across all handles of a cached RocksDB log store.
///
/// A miss reads the whole range from RocksDB. The counters are sampled independently.
#[openraft::macros::since(version = "0.10.3")]
#[derive(Debug, serde::Serialize)]
pub struct TailCacheStats {
    /// Calls to `try_get_log_entries()` served from the cache.
    pub try_get_hits: u64,
    /// Calls to `try_get_log_entries()` delegated to RocksDB.
    pub try_get_misses: u64,
    /// Calls to `limited_get_log_entries()` served from the cache.
    pub limited_get_hits: u64,
    /// Calls to `limited_get_log_entries()` delegated to RocksDB.
    pub limited_get_misses: u64,
}
