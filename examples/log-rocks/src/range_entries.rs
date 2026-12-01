use std::io;
use std::marker::PhantomData;
use std::ops::RangeBounds;

use openraft::RaftTypeConfig;
use openraft::alias::EntryOf;
use openraft::entry::RaftEntry;
use rocksdb::DBRawIterator;

use crate::bin_to_id;
use crate::read_logs_err;

/// The log entries of an index range, read in index order from a raw RocksDB iterator.
///
/// The iterator reads the point-in-time view that RocksDB takes when it is created, so writes made
/// while the entries are read do not change them. It stops at its upper bound, the end of the
/// range, without reading the entry after the range, and it decodes each entry from the value that
/// RocksDB holds, without copying the key and the value first. It ends after the first error.
pub(crate) struct RangeEntries<'a, C, RB> {
    it: DBRawIterator<'a>,
    range: RB,
    done: bool,
    _p: PhantomData<fn() -> C>,
}

impl<'a, C, RB> RangeEntries<'a, C, RB>
where
    C: RaftTypeConfig,
    RB: RangeBounds<u64>,
{
    /// Reads from `it`, which is already positioned at the first entry of `range`.
    pub(crate) fn new(it: DBRawIterator<'a>, range: RB) -> Self {
        Self {
            it,
            range,
            done: false,
            _p: PhantomData,
        }
    }
}

impl<C, RB> Iterator for RangeEntries<'_, C, RB>
where
    C: RaftTypeConfig,
    RB: RangeBounds<u64>,
{
    type Item = Result<EntryOf<C>, io::Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }

        let Some((key, value)) = self.it.item() else {
            // The iterator is past its upper bound or the last entry, or it failed.
            self.done = true;
            return self.it.status().err().map(|e| Err(read_logs_err(e)));
        };

        let index = bin_to_id(key);
        if !self.range.contains(&index) {
            self.done = true;
            return None;
        }

        let entry = match serde_json::from_slice::<EntryOf<C>>(value) {
            Ok(entry) => entry,
            Err(e) => {
                self.done = true;
                return Some(Err(read_logs_err(e)));
            }
        };
        assert_eq!(index, entry.index());

        self.it.next();
        Some(Ok(entry))
    }
}
