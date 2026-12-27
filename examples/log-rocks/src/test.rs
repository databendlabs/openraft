use std::collections::BTreeSet;
use std::fmt::Debug;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;

use futures_util::StreamExt;
use futures_util::stream;
use openraft::LogState;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::RaftSnapshotBuilder;
use openraft::RaftState;
use openraft::StorageError;
use openraft::StorageHelper;
use openraft::Vote;
use openraft::alias::LogIdOf;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftStateMachine;
use openraft::testing::blank_ent;
use openraft::testing::log::StoreBuilder;
use openraft::testing::log::Suite;
use openraft::testing::log_id;
use openraft::testing::membership_ent;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::BlockConfig;
use openraft_memstore::MemStateMachine;
use openraft_memstore::TypeConfig;
use tempfile::TempDir;

use crate::RocksLogStore;
use crate::id_to_bin;
use crate::meta;

mod tail_cache_test;

/// Builds a `RocksLogStore` in a fresh temporary directory, which lives as long as the test.
struct RocksStoreBuilder {
    cache_entries: usize,
}

impl StoreBuilder<TypeConfig, RocksLogStore<TypeConfig>, Arc<MemStateMachine>, TempDir> for RocksStoreBuilder {
    async fn build(
        &self,
    ) -> Result<(TempDir, RocksLogStore<TypeConfig>, Arc<MemStateMachine>), StorageError<TypeConfig>> {
        let temp_dir = TempDir::new().map_err(|e| StorageError::write(TypeConfig::err_from_error(&e)))?;

        let log_store = RocksLogStore::open_with_tail_cache(temp_dir.path(), self.cache_entries)
            .map_err(|e| StorageError::write(TypeConfig::err_from_error(&e)))?;

        let sm = Arc::new(MemStateMachine::new(BlockConfig::default()));

        Ok((temp_dir, log_store, sm))
    }

    /// Drops the store, which releases the DB lock once the last handle drops, and opens the DB
    /// again.
    async fn reopen(
        &self,
        temp_dir: &TempDir,
        log_store: RocksLogStore<TypeConfig>,
    ) -> Result<RocksLogStore<TypeConfig>, StorageError<TypeConfig>> {
        drop(log_store);
        RocksLogStore::open_with_tail_cache(temp_dir.path(), self.cache_entries)
            .map_err(|e| StorageError::read(TypeConfig::err_from_error(&e)))
    }
}

#[test]
fn test_rocks_log_store() {
    TypeConfig::run(async {
        Suite::test_all(RocksStoreBuilder { cache_entries: 0 }).await.unwrap();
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

fn log_state(
    last_purged_log_id: Option<LogIdOf<TypeConfig>>,
    last_log_id: Option<LogIdOf<TypeConfig>>,
) -> LogState<TypeConfig> {
    LogState {
        last_purged_log_id,
        last_log_id,
    }
}

/// Closes `store` and opens it again at `path`, as a restart does. Then it recovers the initial
/// state with a state machine that has applied a membership entry at index 10 of term 1 and holds
/// a snapshot through it.
async fn restart_with_snapshot_at_10(
    store: RocksLogStore<TypeConfig>,
    path: &Path,
) -> (RocksLogStore<TypeConfig>, RaftState<TypeConfig>) {
    drop(store);
    let mut store = RocksLogStore::<TypeConfig>::open(path).unwrap();

    let mut sm = Arc::new(MemStateMachine::new(BlockConfig::default()));
    let entry = membership_ent::<TypeConfig>(1, 1, 10, vec![BTreeSet::from([1])]);
    sm.apply(stream::iter([Ok((entry, None))])).await.unwrap();
    sm.get_snapshot_builder().await.build_snapshot().await.unwrap();

    let state = StorageHelper::new(&mut store, &mut sm).with_id(1).get_initial_state().await.unwrap();
    (store, state)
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

/// A purge removes the entries through its log ID. Once no entry is left after it, the purge point
/// is also the last log ID, and the store reports the same state after it is reopened.
#[test]
fn test_purge_below_at_and_beyond_the_tail() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
        append(&mut store, 1, 1..=5).await;

        tracing::info!("--- purge below the tail, through index 2: entries 3..=5 remain");
        {
            store.purge(log_id_1(1, 2)).await.unwrap();
            let want = log_state(Some(log_id_1(1, 2)), Some(log_id_1(1, 5)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(vec![3, 4, 5], read_indexes(&mut store, ..).await);
        }

        tracing::info!("--- purge at the tail, through index 5: no entry remains");
        {
            store.purge(log_id_1(1, 5)).await.unwrap();
            let want = log_state(Some(log_id_1(1, 5)), Some(log_id_1(1, 5)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut store, ..).await);
        }

        tracing::info!("--- purge beyond the tail, through index 10 of term 2, as a snapshot install does");
        {
            store.purge(log_id_1(2, 10)).await.unwrap();
            let want = log_state(Some(log_id_1(2, 10)), Some(log_id_1(2, 10)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut store, ..).await);
        }

        tracing::info!("--- reopen the store: it reports the same state");
        {
            drop(store);
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            let want = log_state(Some(log_id_1(2, 10)), Some(log_id_1(2, 10)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut store, ..).await);
        }
    });
}

/// Truncating deletes the entry at `u64::MAX` with the rest of the suffix, and truncating after
/// `u64::MAX` deletes nothing, because no index follows it.
#[test]
fn test_truncate_after_at_u64_max() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
        let max = u64::MAX;
        append(&mut store, 1, [1, 2, max - 1, max]).await;

        tracing::info!("--- truncate after index u64::MAX: no index follows it, every entry remains");
        {
            store.truncate_after(Some(log_id_1(1, max))).await.unwrap();
            assert_eq!(vec![1, 2, max - 1, max], read_indexes(&mut store, ..).await);
        }

        tracing::info!("--- truncate after index 1: entries 2, u64::MAX - 1 and u64::MAX are deleted");
        {
            store.truncate_after(Some(log_id_1(1, 1))).await.unwrap();
            assert_eq!(vec![1], read_indexes(&mut store, ..).await);
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut store, max..=max).await);
        }

        tracing::info!("--- truncate every entry: entries 1, u64::MAX - 1 and u64::MAX are deleted");
        {
            append(&mut store, 1, [max - 1, max]).await;
            store.truncate_after(None).await.unwrap();
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut store, ..).await);
            assert_eq!(log_state(None, None), store.get_log_state().await.unwrap());
        }
    });
}

/// A purge through `u64::MAX - 1` keeps the entry at `u64::MAX`, and a purge through `u64::MAX`
/// deletes it, so a new reader returns no entry.
#[test]
fn test_purge_through_u64_max() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
        let max = u64::MAX;
        append(&mut store, 1, [max - 2, max - 1, max]).await;

        tracing::info!("--- purge through index u64::MAX - 1: only the entry at u64::MAX remains");
        {
            store.purge(log_id_1(1, max - 1)).await.unwrap();
            let want = log_state(Some(log_id_1(1, max - 1)), Some(log_id_1(1, max)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(vec![max], read_indexes(&mut store, ..).await);
        }

        tracing::info!("--- purge through index u64::MAX: a new reader returns no entry");
        {
            store.purge(log_id_1(1, max)).await.unwrap();
            let want = log_state(Some(log_id_1(1, max)), Some(log_id_1(1, max)));
            assert_eq!(want, store.get_log_state().await.unwrap());

            let mut reader = store.get_log_reader().await;
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut reader, ..).await);
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut reader, max..=max).await);
        }
    });
}

/// Earlier versions of `purge()` wrote the purge point, then deleted the entries in a second
/// write. Opening a store that a crash between the two writes left deletes the entries at or
/// before the purge point: `get_log_state()` and a new reader agree on the purged prefix, and an
/// entry after the purge point is still the tail.
#[test]
fn test_log_state_after_an_interrupted_two_write_purge() {
    TypeConfig::run(async {
        tracing::info!("--- the purge point is past every entry: it is the tail");
        {
            let temp_dir = TempDir::new().unwrap();
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            append(&mut store, 1, 1..=2).await;
            store.put_meta::<meta::LastPurged>(&log_id_1(1, 10)).unwrap();

            drop(store);
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();

            let want = log_state(Some(log_id_1(1, 10)), Some(log_id_1(1, 10)));
            assert_eq!(want, store.get_log_state().await.unwrap());

            let mut reader = store.get_log_reader().await;
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut reader, ..).await);
        }

        tracing::info!("--- the purge point is at u64::MAX: the entry at u64::MAX is deleted too");
        {
            let temp_dir = TempDir::new().unwrap();
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            append(&mut store, 1, [1, u64::MAX]).await;
            store.put_meta::<meta::LastPurged>(&log_id_1(1, u64::MAX)).unwrap();

            drop(store);
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();

            let want = log_state(Some(log_id_1(1, u64::MAX)), Some(log_id_1(1, u64::MAX)));
            assert_eq!(want, store.get_log_state().await.unwrap());

            let mut reader = store.get_log_reader().await;
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut reader, ..).await);
        }

        tracing::info!("--- purge point inside the entries: 11..=12 remain; the next purge drops the rest");
        {
            let temp_dir = TempDir::new().unwrap();
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            append(&mut store, 1, 1..=12).await;
            store.put_meta::<meta::LastPurged>(&log_id_1(1, 10)).unwrap();

            drop(store);
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();

            let want = log_state(Some(log_id_1(1, 10)), Some(log_id_1(1, 12)));
            assert_eq!(want, store.get_log_state().await.unwrap());

            let mut reader = store.get_log_reader().await;
            assert_eq!(vec![11, 12], read_indexes(&mut reader, ..).await);
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut reader, ..=10).await);

            store.purge(log_id_1(1, 11)).await.unwrap();
            let want = log_state(Some(log_id_1(1, 11)), Some(log_id_1(1, 12)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(vec![12], read_indexes(&mut store, ..).await);
        }

        tracing::info!("--- an entry after the purge point has a smaller log ID: the range stays inverted");
        {
            let temp_dir = TempDir::new().unwrap();
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            append(&mut store, 1, 1..=12).await;
            store.put_meta::<meta::LastPurged>(&log_id_1(2, 10)).unwrap();

            drop(store);
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();

            let want = log_state(Some(log_id_1(2, 10)), Some(log_id_1(1, 12)));
            assert_eq!(want, store.get_log_state().await.unwrap());

            let mut reader = store.get_log_reader().await;
            assert_eq!(vec![11, 12], read_indexes(&mut reader, ..).await);

            let mut sm = Arc::new(MemStateMachine::new(BlockConfig::default()));
            let res = StorageHelper::new(&mut store, &mut sm).with_id(1).get_initial_state().await;
            let err = res.unwrap_err();
            assert!(err.to_string().contains("inverted log order"), "{err}");
        }
    });
}

/// A follower with entries 1..=2 installs a snapshot through index 10, then purges through it.
/// Wherever a crash stops the purge, the node restarts from the snapshot.
#[test]
fn test_restart_from_a_snapshot_beyond_the_tail() {
    TypeConfig::run(async {
        tracing::info!("--- crash before the purge: entries 1..=2 remain without a purge point");
        {
            let temp_dir = TempDir::new().unwrap();
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            store.save_vote(&Vote::new_committed(1, 1)).await.unwrap();
            append(&mut store, 1, 1..=2).await;

            let (mut store, state) = restart_with_snapshot_at_10(store, temp_dir.path()).await;
            assert_eq!(Some(&log_id_1(1, 10)), state.log_ids.purged());
            assert_eq!(Some(&log_id_1(1, 10)), state.log_ids.last());
            let want = log_state(Some(log_id_1(1, 10)), Some(log_id_1(1, 10)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut store, ..).await);
        }

        tracing::info!("--- crash in an earlier two-write purge: the purge point is written, 1..=2 remain");
        {
            let temp_dir = TempDir::new().unwrap();
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            store.save_vote(&Vote::new_committed(1, 1)).await.unwrap();
            append(&mut store, 1, 1..=2).await;
            store.put_meta::<meta::LastPurged>(&log_id_1(1, 10)).unwrap();

            let (mut store, state) = restart_with_snapshot_at_10(store, temp_dir.path()).await;
            assert_eq!(Some(&log_id_1(1, 10)), state.log_ids.purged());
            assert_eq!(Some(&log_id_1(1, 10)), state.log_ids.last());
            let want = log_state(Some(log_id_1(1, 10)), Some(log_id_1(1, 10)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut store, ..).await);
        }

        tracing::info!("--- crash after the purge: the purge point is written and entries 1..=2 are deleted");
        {
            let temp_dir = TempDir::new().unwrap();
            let mut store = RocksLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            store.save_vote(&Vote::new_committed(1, 1)).await.unwrap();
            append(&mut store, 1, 1..=2).await;
            store.purge(log_id_1(1, 10)).await.unwrap();

            let (mut store, state) = restart_with_snapshot_at_10(store, temp_dir.path()).await;
            assert_eq!(Some(&log_id_1(1, 10)), state.log_ids.purged());
            assert_eq!(Some(&log_id_1(1, 10)), state.log_ids.last());
            let want = log_state(Some(log_id_1(1, 10)), Some(log_id_1(1, 10)));
            assert_eq!(want, store.get_log_state().await.unwrap());
            assert_eq!(Vec::<u64>::new(), read_indexes(&mut store, ..).await);
        }
    });
}
