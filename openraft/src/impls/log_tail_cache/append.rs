use std::collections::VecDeque;

use openraft_macros::since;

use super::push_entry;
use crate::RaftTypeConfig;
use crate::type_config::alias::EntryOf;

/// Decoded entries retained while a store prepares one append.
///
/// Create this buffer with [`LogTailCache::stage_append`](super::LogTailCache::stage_append).
/// It holds at most the cache capacity, even when the store appends a larger batch.
#[since(version = "0.10.3")]
#[derive(Debug)]
pub struct LogTailCacheAppend<C>
where C: RaftTypeConfig
{
    capacity: usize,
    pub(super) first_written: Option<u64>,
    pub(super) entries: VecDeque<EntryOf<C>>,
}

impl<C> LogTailCacheAppend<C>
where C: RaftTypeConfig
{
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            first_written: None,
            entries: VecDeque::new(),
        }
    }

    /// Stage the next entry after preparing the store's write for it.
    #[since(version = "0.10.3")]
    pub fn push(&mut self, entry: EntryOf<C>) {
        let index = entry.index();
        self.first_written = Some(self.first_written.map_or(index, |first| first.min(index)));
        push_entry::<C>(&mut self.entries, self.capacity, entry);
    }
}
