//! Provide a RocksDB-backed log storage implementation for examples.

#![deny(unused_crate_dependencies)]
// The unit tests do not use every dev-dependency: `criterion` is for `benches/`.
#![cfg_attr(test, allow(unused_crate_dependencies))]
#![deny(unused_qualifications)]
#![allow(clippy::uninlined_format_args)]

mod range_entries;
mod tail_cache;
#[cfg(test)]
mod test;

use std::collections::VecDeque;
use std::error::Error;
use std::fmt::Debug;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::path::Path;
use std::sync::Arc;

use byteorder::BigEndian;
use byteorder::ReadBytesExt;
use byteorder::WriteBytesExt;
use futures_util::Stream;
use futures_util::stream;
use meta::StoreMeta;
use openraft::LogState;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::RaftTypeConfig;
use openraft::alias::EntryOf;
use openraft::alias::LogIdOf;
use openraft::alias::VoteOf;
use openraft::macros::since;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::type_config::TypeConfigExt;
use range_entries::RangeEntries;
use rocksdb::ColumnFamily;
use rocksdb::ColumnFamilyDescriptor;
use rocksdb::DB;
use rocksdb::Options;
use rocksdb::ReadOptions;
use rocksdb::WriteBatch;

use self::tail_cache::TailCache;
pub use self::tail_cache::TailCacheStats;

#[derive(Debug, Clone)]
pub struct RocksLogStore<C>
where C: RaftTypeConfig
{
    db: Arc<DB>,
    tail: Option<Arc<TailCache<C>>>,
}

impl<C> RocksLogStore<C>
where C: RaftTypeConfig
{
    /// Open a standalone RocksDB log store at the provided path.
    pub fn open<P>(db_path: P) -> Result<Self, io::Error>
    where P: AsRef<Path> {
        let mut options = Options::default();
        options.create_missing_column_families(true);
        options.create_if_missing(true);
        let descriptors =
            ["meta", "logs"].into_iter().map(|name| ColumnFamilyDescriptor::new(name, Options::default()));
        let db = DB::open_cf_descriptors(&options, db_path, descriptors).map_err(io::Error::other)?;
        Self::new(Arc::new(db))
    }

    /// Open a standalone store and keep up to `entries` newly appended, decoded entries in memory.
    ///
    /// Zero disables the cache. The cache starts empty, is shared by all readers, and does not
    /// change when an append is flushed. Hits still clone each returned entry. The limit counts
    /// entries, not bytes.
    #[since(version = "0.10.3")]
    pub fn open_with_tail_cache<P>(db_path: P, entries: usize) -> Result<Self, io::Error>
    where
        P: AsRef<Path>,
        EntryOf<C>: Clone,
    {
        let mut store = Self::open(db_path)?;
        store.tail = (entries > 0).then(|| Arc::new(TailCache::new(entries)));
        Ok(store)
    }

    /// Read the cache counters, or `None` when the cache is disabled.
    #[since(version = "0.10.3")]
    pub fn tail_cache_stats(&self) -> Option<TailCacheStats> {
        self.tail.as_ref().map(|tail| tail.stats())
    }

    /// Creates a log store on `db`, which must have the `meta` and `logs` column families.
    ///
    /// Earlier versions of `purge()` recorded the purge point and deleted the purged entries in
    /// two writes, so a crash between them could keep entries at or before the purge point. This
    /// deletes such entries, so that no reader returns a purged entry.
    pub fn new(db: Arc<DB>) -> Result<Self, io::Error> {
        db.cf_handle("meta").expect("column family `meta` not found");
        db.cf_handle("logs").expect("column family `logs` not found");

        let store = Self { db, tail: None };
        store.delete_purged_entries()?;
        Ok(store)
    }

    /// Deletes the entries at or before the purge point, which an interrupted two-write purge of
    /// an earlier version could leave.
    ///
    /// Afterwards the last entry, if any, is after the purge point. `purge()` now deletes the
    /// entries in the batch that records the purge point, so this reads the first key and writes
    /// nothing unless that key is at or before the purge point.
    ///
    /// The deletion needs no flush: a crash that loses it keeps the entries, and the next open
    /// deletes them again.
    fn delete_purged_entries(&self) -> Result<(), io::Error> {
        let Some(purged) = self.get_meta::<meta::LastPurged>()? else {
            return Ok(());
        };

        let first = {
            let mut it = self.db.raw_iterator_cf(self.cf_logs());
            it.seek_to_first();
            match it.key() {
                Some(key) => bin_to_id(key),
                None => return it.status().map_err(read_logs_err),
            }
        };

        if first > purged.index() {
            return Ok(());
        }

        // Delete `[0, purged]` as `[0, purged)` and `purged`: `purged + 1` overflows at `u64::MAX`.
        let mut batch = WriteBatch::default();
        batch.delete_range_cf(self.cf_logs(), id_to_bin(0), id_to_bin(purged.index()));
        batch.delete_cf(self.cf_logs(), id_to_bin(purged.index()));
        self.db.write(batch).map_err(|e| io::Error::other(e.to_string()))
    }

    fn cf_meta(&self) -> &ColumnFamily {
        self.db.cf_handle("meta").unwrap()
    }

    fn cf_logs(&self) -> &ColumnFamily {
        self.db.cf_handle("logs").unwrap()
    }

    /// Get a store metadata.
    ///
    /// It returns `None` if the store does not have such a metadata stored.
    fn get_meta<M: StoreMeta<C>>(&self) -> Result<Option<M::Value>, io::Error> {
        let bytes = self.db.get_cf(self.cf_meta(), M::KEY).map_err(|e| io::Error::other(e.to_string()))?;

        let Some(bytes) = bytes else {
            return Ok(None);
        };

        let t = serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        Ok(Some(t))
    }

    /// Save a store metadata.
    fn put_meta<M: StoreMeta<C>>(&self, value: &M::Value) -> Result<(), io::Error> {
        let json_value = serde_json::to_vec(value).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        self.db.put_cf(self.cf_meta(), M::KEY, json_value).map_err(|e| io::Error::other(e.to_string()))?;

        Ok(())
    }

    /// Write the log batch and update the cache in the same critical section. Reads that cannot
    /// acquire the cache lock use a RocksDB snapshot instead.
    fn write_log_batch<F>(&self, batch: WriteBatch, update: F) -> io::Result<()>
    where F: FnOnce(&TailCache<C>, &mut VecDeque<EntryOf<C>>) {
        let write = || self.db.write(batch).map_err(|e| io::Error::other(e.to_string()));
        match &self.tail {
            Some(tail) => tail.write(write, |entries| update(tail, entries)),
            None => write(),
        }
    }

    /// Make the entries readable, without flushing. Keep the original decoded entries if caching
    /// is enabled, but do not clone the entries or stage more than the cache can hold.
    fn write_entries<I>(&self, entries: I) -> io::Result<()>
    where I: IntoIterator<Item = EntryOf<C>> {
        let mut batch = WriteBatch::default();
        let mut staged = VecDeque::new();
        let mut first_written = u64::MAX;
        for entry in entries {
            let id = id_to_bin(entry.index());
            let value = serde_json::to_vec(&entry).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            batch.put_cf(self.cf_logs(), id, value);
            if let Some(tail) = &self.tail {
                first_written = first_written.min(entry.index());
                tail.push(&mut staged, entry);
            }
        }

        self.write_log_batch(batch, |tail, entries| {
            if !staged.is_empty() {
                tail.invalidate_from(entries, first_written);
            }
            for entry in staged {
                tail.push(entries, entry);
            }
        })
    }

    /// Reads the entries of `range` lazily, in index order.
    fn range_entries<RB>(&self, range: RB) -> RangeEntries<'_, C, RB>
    where RB: RangeBounds<u64> {
        let start = match range.start_bound() {
            Bound::Included(x) => Some(*x),
            Bound::Excluded(x) => x.checked_add(1),
            Bound::Unbounded => Some(0),
        };
        let end = match range.end_bound() {
            Bound::Included(x) => x.checked_add(1),
            Bound::Excluded(x) => Some(*x),
            Bound::Unbounded => None,
        };

        let mut read_options = ReadOptions::default();
        if let Some(end) = end {
            read_options.set_iterate_upper_bound(id_to_bin(end));
        }

        let mut it = self.db.raw_iterator_cf_opt(self.cf_logs(), read_options);
        // A range that starts after `u64::MAX` is empty: the iterator stays unpositioned.
        if let Some(start) = start {
            it.seek(id_to_bin(start));
        }
        RangeEntries::new(it, range)
    }
}

impl<C> RaftLogReader<C> for RocksLogStore<C>
where C: RaftTypeConfig
{
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<EntryOf<C>>, io::Error> {
        if let Some(entries) = self.tail.as_ref().and_then(|tail| tail.try_get(&range)) {
            return Ok(entries);
        }
        self.range_entries(range).collect()
    }

    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> io::Result<Vec<EntryOf<C>>> {
        if let Some(entries) = self.tail.as_ref().and_then(|tail| tail.limited_get(start, end)) {
            return Ok(entries);
        }
        self.range_entries(start..end).collect()
    }

    /// Streams the entries straight from a RocksDB iterator.
    ///
    /// The default implementation reads the range in chunks with `try_get_log_entries()`, which
    /// opens and seeks an iterator for each chunk. One iterator seeks once and reads the whole
    /// range from one point-in-time view.
    async fn entries_stream<RB>(
        &mut self,
        range: RB,
    ) -> impl Stream<Item = Result<EntryOf<C>, io::Error>> + OptionalSend
    where
        RB: RangeBounds<u64> + Clone + Debug + OptionalSend,
    {
        stream::iter(self.range_entries(range))
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, io::Error> {
        self.get_meta::<meta::Vote>()
    }
}

impl<C> RaftLogStorage<C> for RocksLogStore<C>
where C: RaftTypeConfig
{
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error> {
        let last = self.db.iterator_cf(self.cf_logs(), rocksdb::IteratorMode::End).next();

        let last_log_id = match last {
            None => None,
            Some(res) => {
                let (_log_index, entry_bytes) = res.map_err(read_logs_err)?;
                let ent = serde_json::from_slice::<EntryOf<C>>(&entry_bytes).map_err(read_logs_err)?;
                Some(ent.log_id())
            }
        };

        let last_purged_log_id = self.get_meta::<meta::LastPurged>()?;

        // `new()` and `purge()` delete every entry at or before the purge point, so the last entry,
        // if any, is after it and is the tail, even when its log ID is smaller than the purge
        // point: Openraft refuses to start from such an inverted range. Without an entry, the purge
        // point is the tail.
        let last_log_id = last_log_id.or_else(|| last_purged_log_id.clone());

        Ok(LogState {
            last_purged_log_id,
            last_log_id,
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<C>) -> Result<(), io::Error> {
        self.put_meta::<meta::Vote>(vote)?;

        // Vote must be persisted to disk before returning.
        let db = self.db.clone();
        C::spawn_blocking(move || db.flush_wal(true).map_err(|e| io::Error::other(e.to_string()))).await??;

        Ok(())
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> Result<(), io::Error>
    where I: IntoIterator<Item = EntryOf<C>> + Send {
        self.write_entries(entries)?;

        // Make sure the logs are persisted to disk before invoking the callback.
        //
        // But the above `write()` must be called in this function, not in another task.
        // Because when the function returns, it requires the log entries can be read.
        let db = self.db.clone();
        std::thread::spawn(move || {
            let res = db.flush_wal(true).map_err(io::Error::other);
            // Drop this DB handle before the callback reports completion: a caller that then
            // drops the store can reopen the DB, which stays locked until its last handle drops.
            drop(db);
            callback.io_completed(res);
        });

        // Return now, and the callback will be invoked later when IO is done.
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        tracing::debug!("truncate_after: ({:?}, +oo)", last_log_id);

        // The suffix starts at the index after `last_log_id`. No index follows `u64::MAX`, so
        // there is no suffix to delete after it.
        let start_index = match last_log_id {
            Some(log_id) => match log_id.index().checked_add(1) {
                Some(index) => index,
                None => return Ok(()),
            },
            None => 0,
        };

        // Delete `[start_index, u64::MAX]` as `[start_index, u64::MAX)` and `u64::MAX`, in one
        // batch: a range deletion excludes its end key, and no key follows `u64::MAX`.
        let mut batch = WriteBatch::default();
        batch.delete_range_cf(self.cf_logs(), id_to_bin(start_index), id_to_bin(u64::MAX));
        batch.delete_cf(self.cf_logs(), id_to_bin(u64::MAX));

        // Truncating does not need to be persisted.
        self.write_log_batch(batch, |tail, entries| tail.invalidate_from(entries, start_index))
    }

    async fn purge(&mut self, log_id: LogIdOf<C>) -> Result<(), io::Error> {
        tracing::debug!("delete_log: [0, {:?}]", log_id);

        // Record the purge point and delete the entries in one atomic batch, so that a crash keeps
        // both or neither. Two separate writes can leave the purge point together with entries it
        // covers, which `new()` must then delete.
        //
        // Delete `[0, index]` as `[0, index)` and `index`: `index + 1` overflows at `u64::MAX`.
        let index = log_id.index();
        let purged = serde_json::to_vec(&log_id).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut batch = WriteBatch::default();
        batch.put_cf(self.cf_meta(), <meta::LastPurged as StoreMeta<C>>::KEY, purged);
        batch.delete_range_cf(self.cf_logs(), id_to_bin(0), id_to_bin(index));
        batch.delete_cf(self.cf_logs(), id_to_bin(index));

        // Purging does not need to be persistent: a crash that loses the batch brings back the
        // entries together with the previous purge point, and Openraft purges them again later.
        self.write_log_batch(batch, |_, entries| {
            while entries.front().is_some_and(|entry| entry.index() <= index) {
                entries.pop_front();
            }
        })
    }
}

/// Metadata of a raft-store.
///
/// In raft, except logs and state machine, the store also has to store several piece of metadata.
/// This sub mod defines the key-value pairs of these metadata.
mod meta {
    use openraft::RaftTypeConfig;
    use openraft::alias::LogIdOf;
    use openraft::alias::VoteOf;

    /// Defines metadata key and value
    pub(crate) trait StoreMeta<C>
    where C: RaftTypeConfig
    {
        /// The key used to store in rocksdb
        const KEY: &'static str;

        /// The type of the value to store
        type Value: serde::Serialize + serde::de::DeserializeOwned;
    }

    pub(crate) struct LastPurged {}
    pub(crate) struct Vote {}

    impl<C> StoreMeta<C> for LastPurged
    where C: RaftTypeConfig
    {
        const KEY: &'static str = "last_purged_log_id";
        type Value = LogIdOf<C>;
    }
    impl<C> StoreMeta<C> for Vote
    where C: RaftTypeConfig
    {
        const KEY: &'static str = "vote";
        type Value = VoteOf<C>;
    }
}

/// converts an id to a byte vector for storing in the database.
/// Note that we're using big endian encoding to ensure correct sorting of keys
fn id_to_bin(id: u64) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8);
    buf.write_u64::<BigEndian>(id).unwrap();
    buf
}

fn bin_to_id(buf: &[u8]) -> u64 {
    (&buf[0..8]).read_u64::<BigEndian>().unwrap()
}

fn read_logs_err(e: impl Error + 'static) -> io::Error {
    io::Error::other(e.to_string())
}
