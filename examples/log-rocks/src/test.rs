use std::fmt::Debug;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::pin::pin;
use std::sync::Arc;

use futures_util::StreamExt;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::StorageError;
use openraft::alias::LogIdOf;
use openraft::entry::RaftEntry;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::testing::blank_ent;
use openraft::testing::log::StoreBuilder;
use openraft::testing::log::Suite;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::BlockConfig;
use openraft_memstore::MemStateMachine;
use openraft_memstore::TypeConfig;
use tempfile::TempDir;

use crate::RocksLogStore;
use crate::id_to_bin;

/// Builds a `RocksLogStore` in a fresh temporary directory, which lives as long as the test.
struct RocksStoreBuilder {}

impl StoreBuilder<TypeConfig, RocksLogStore<TypeConfig>, Arc<MemStateMachine>, TempDir> for RocksStoreBuilder {
    async fn build(
        &self,
    ) -> Result<(TempDir, RocksLogStore<TypeConfig>, Arc<MemStateMachine>), StorageError<TypeConfig>> {
        let temp_dir = TempDir::new().map_err(|e| StorageError::write(TypeConfig::err_from_error(&e)))?;

        let log_store =
            RocksLogStore::open(temp_dir.path()).map_err(|e| StorageError::write(TypeConfig::err_from_error(&e)))?;

        let sm = Arc::new(MemStateMachine::new(BlockConfig::default()));

        Ok((temp_dir, log_store, sm))
    }
}

#[test]
fn test_rocks_log_store() {
    TypeConfig::run(async {
        Suite::test_all(RocksStoreBuilder {}).await.unwrap();
    });
}

fn log_id_1(term: u64, index: u64) -> LogIdOf<TypeConfig> {
    log_id::<TypeConfig>(term, 1, index)
}

/// Appends blank entries of `term` at `indexes`, and waits until they are flushed.
async fn append<I>(store: &mut RocksLogStore<TypeConfig>, term: u64, indexes: I)
where I: IntoIterator<Item = u64> {
    let (tx, rx) = TypeConfig::oneshot();
    let entries: Vec<_> = indexes.into_iter().map(|index| blank_ent::<TypeConfig>(term, 1, index)).collect();
    store.append(entries, IOFlushed::signal(tx)).await.unwrap();
    rx.await.unwrap().unwrap();
}

/// Reads `range` with `entries_stream()` and with `try_get_log_entries()`, which must return the
/// same entries, and returns their log IDs.
async fn read_log_ids<RB>(store: &mut RocksLogStore<TypeConfig>, range: RB) -> Vec<LogIdOf<TypeConfig>>
where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
    let stream = store.entries_stream(range.clone()).await;
    let streamed: Vec<_> = stream.map(|entry| entry.unwrap().log_id()).collect().await;

    let entries = store.try_get_log_entries(range.clone()).await.unwrap();
    let listed: Vec<_> = entries.iter().map(|entry| entry.log_id()).collect();

    assert_eq!(listed, streamed, "range: {:?}", range);
    streamed
}

async fn read_indexes<RB>(store: &mut RocksLogStore<TypeConfig>, range: RB) -> Vec<u64>
where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
    read_log_ids(store, range).await.iter().map(|log_id| log_id.index()).collect()
}

/// Every kind of range bound reads exactly the stored entries inside it, including around purged
/// and truncated entries and at `u64::MAX`.
#[test]
fn test_entries_stream_range_bounds() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();

        tracing::info!("--- keep entries 3..=8: append 1..=10, purge through 2 and truncate after 8");
        {
            append(&mut store, 1, 1..=10).await;
            store.purge(log_id_1(1, 2)).await.unwrap();
            store.truncate_after(Some(log_id_1(1, 8))).await.unwrap();
        }

        tracing::info!("--- read ranges inside and around the stored entries");
        {
            let none = Vec::<u64>::new();
            assert_eq!(vec![4, 5, 6], read_indexes(&mut store, 4..7).await);
            assert_eq!(vec![4, 5, 6, 7], read_indexes(&mut store, 4..=7).await);
            let excluded_start = (Bound::Excluded(4), Bound::Included(6));
            assert_eq!(vec![5, 6], read_indexes(&mut store, excluded_start).await);
            assert_eq!(
                vec![3, 4],
                read_indexes(&mut store, 0..5).await,
                "starts before the first entry"
            );
            assert_eq!(
                vec![7, 8],
                read_indexes(&mut store, 7..100).await,
                "ends after the last entry"
            );
            assert_eq!(vec![3, 4, 5, 6, 7, 8], read_indexes(&mut store, ..).await);
            assert_eq!(none, read_indexes(&mut store, 5..5).await, "empty range");
            assert_eq!(none, read_indexes(&mut store, 1..=2).await, "purged entries");
            assert_eq!(none, read_indexes(&mut store, 9..).await, "truncated entries");
        }

        tracing::info!("--- bounds at u64::MAX do not overflow");
        {
            let none = Vec::<u64>::new();
            let after_max = (Bound::Excluded(u64::MAX), Bound::Unbounded);
            assert_eq!(none, read_indexes(&mut store, after_max).await);
            assert_eq!(vec![3, 4, 5, 6, 7, 8], read_indexes(&mut store, 0..=u64::MAX).await);
        }
    });
}

/// A stream returns the entries that exist when it is created, even if the log changes while it
/// is read.
#[test]
fn test_entries_stream_reads_a_point_in_time_view() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
        append(&mut store, 1, 1..=5).await;

        let mut reader = store.get_log_reader().await;
        let mut stream = pin!(reader.entries_stream(1..=5).await);
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(log_id_1(1, 1), first.log_id());

        tracing::info!("--- replace entries 3..=5 with an entry of term 2 while the stream is open");
        {
            store.truncate_after(Some(log_id_1(1, 2))).await.unwrap();
            append(&mut store, 2, [3]).await;
        }

        tracing::info!("--- the open stream still returns the entries it started with");
        {
            let rest: Vec<_> = stream.map(|entry| entry.unwrap().log_id()).collect().await;
            let want = vec![log_id_1(1, 2), log_id_1(1, 3), log_id_1(1, 4), log_id_1(1, 5)];
            assert_eq!(want, rest);
        }

        tracing::info!("--- a new stream reads the changed log");
        {
            let want = vec![log_id_1(1, 1), log_id_1(1, 2), log_id_1(2, 3)];
            assert_eq!(want, read_log_ids(&mut store, 1..=5).await);
        }
    });
}

/// A stored value that does not decode ends the stream with an error, after the entries before it.
#[test]
fn test_entries_stream_returns_a_read_error_then_ends() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
        append(&mut store, 1, 1..=5).await;

        tracing::info!("--- overwrite the stored value of entry 3 with bytes that do not decode");
        store.db.put_cf(store.cf_logs(), id_to_bin(3), b"not an entry").unwrap();

        tracing::info!("--- the stream returns entries 1 and 2, then the error, then nothing");
        {
            let results: Vec<_> = store.entries_stream(1..=5).await.collect().await;
            assert_eq!(3, results.len(), "the stream ends after the error: {:?}", results);
            assert_eq!(log_id_1(1, 1), results[0].as_ref().unwrap().log_id());
            assert_eq!(log_id_1(1, 2), results[1].as_ref().unwrap().log_id());
            assert!(results[2].is_err());
        }

        tracing::info!("--- try_get_log_entries() returns the error");
        {
            let res = store.try_get_log_entries(1..=5).await;
            assert!(res.is_err());
        }
    });
}
