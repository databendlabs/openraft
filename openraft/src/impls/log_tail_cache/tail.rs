use std::collections::VecDeque;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::sync::RwLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

use super::LogTailCacheStats;
use crate::RaftTypeConfig;
use crate::type_config::alias::EntryOf;

#[derive(Debug)]
pub(super) struct Tail<C>
where C: RaftTypeConfig
{
    pub(super) capacity: usize,
    // `None` bypasses the cache while a write is in flight or after it fails or is cancelled.
    entries: RwLock<Option<VecDeque<EntryOf<C>>>>,
    pub(super) try_get: ReadCounts,
    pub(super) limited_get: ReadCounts,
}

impl<C> Tail<C>
where C: RaftTypeConfig
{
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: RwLock::default(),
            try_get: ReadCounts::default(),
            limited_get: ReadCounts::default(),
        }
    }

    // Only the writer takes and publishes the tail. It holds no lock across the store's await.
    pub(super) fn take_entries(&self) -> VecDeque<EntryOf<C>> {
        self.entries.write().unwrap().take().unwrap_or_default()
    }

    pub(super) fn publish(&self, entries: VecDeque<EntryOf<C>>) {
        *self.entries.write().unwrap() = Some(entries);
    }

    pub(super) fn get<RB>(&self, range: &RB) -> Option<Vec<EntryOf<C>>>
    where
        RB: RangeBounds<u64>,
        EntryOf<C>: Clone,
    {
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
        let entries = entries.as_ref()?;
        let base = entries.front()?.index();
        let start = usize::try_from(first.checked_sub(base)?).ok()?;
        let end = usize::try_from(last.checked_sub(base)?).ok()?;
        if start > end || end >= entries.len() {
            return None;
        }
        Some(entries.range(start..=end).cloned().collect())
    }

    pub(super) fn stats(&self) -> LogTailCacheStats {
        LogTailCacheStats {
            try_get_hits: self.try_get.hits.load(Relaxed),
            try_get_misses: self.try_get.misses.load(Relaxed),
            limited_get_hits: self.limited_get.hits.load(Relaxed),
            limited_get_misses: self.limited_get.misses.load(Relaxed),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct ReadCounts {
    hits: AtomicU64,
    misses: AtomicU64,
}

impl ReadCounts {
    pub(super) fn record(&self, hit: bool) {
        let counter = if hit { &self.hits } else { &self.misses };
        counter.fetch_add(1, Relaxed);
    }
}
