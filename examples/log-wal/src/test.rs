use std::fmt::Debug;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::sync::Arc;

use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::StorageError;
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

use crate::WalLogStore;

/// Builds a `WalLogStore` in a fresh temporary directory.
///
/// The directory is returned as the guard `G`, so it lives as long as the test
/// and is removed after it.
struct WalStoreBuilder {}

impl StoreBuilder<TypeConfig, WalLogStore<TypeConfig>, Arc<MemStateMachine>, TempDir> for WalStoreBuilder {
    async fn build(
        &self,
    ) -> Result<(TempDir, WalLogStore<TypeConfig>, Arc<MemStateMachine>), StorageError<TypeConfig>> {
        let temp_dir = TempDir::new().map_err(|e| StorageError::write(TypeConfig::err_from_error(&e)))?;

        let dir = temp_dir.path().display().to_string();
        let log_store = WalLogStore::open(dir).map_err(|e| StorageError::write(TypeConfig::err_from_error(&e)))?;

        let sm = Arc::new(MemStateMachine::new(BlockConfig::default()));

        Ok((temp_dir, log_store, sm))
    }
}

#[test]
fn test_wal_log_store() {
    TypeConfig::run(async {
        Suite::test_all(WalStoreBuilder {}).await.unwrap();
    });
}

/// Opens a `WalLogStore` in a fresh temporary directory, which the caller keeps for the test.
fn open_store() -> (TempDir, WalLogStore<TypeConfig>) {
    let temp_dir = TempDir::new().unwrap();
    let store = WalLogStore::open(temp_dir.path().display().to_string()).unwrap();
    (temp_dir, store)
}

/// Appends blank entries of term 1 at `indexes`, and waits until they are flushed.
async fn append<I>(store: &mut WalLogStore<TypeConfig>, indexes: I)
where I: IntoIterator<Item = u64> {
    let (tx, rx) = TypeConfig::oneshot();
    let entries: Vec<_> = indexes.into_iter().map(|index| blank_ent::<TypeConfig>(1, 1, index)).collect();
    store.append(entries, IOFlushed::signal(tx)).await.unwrap();
    rx.await.unwrap().unwrap();
}

async fn read_indexes<RB>(store: &mut WalLogStore<TypeConfig>, range: RB) -> Result<Vec<u64>, io::Error>
where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
    let entries = store.try_get_log_entries(range).await?;
    Ok(entries.iter().map(|entry| entry.log_id().index()).collect())
}

/// Every kind of range bound reads exactly the stored entries inside it, including bounds at
/// `u64::MAX`, which a conversion to an exclusive end must not overflow.
#[test]
fn test_try_get_log_entries_range_bounds() {
    TypeConfig::run(async {
        let (_temp_dir, mut store) = open_store();
        let none = Vec::<u64>::new();
        let all: Vec<u64> = (0..=10).collect();

        tracing::info!("--- store entries 0..=10");
        append(&mut store, 0..=10).await;

        tracing::info!("--- ordinary bounds read exactly the stored entries inside them");
        {
            assert_eq!(vec![4, 5, 6], read_indexes(&mut store, 4..7).await.unwrap());
            assert_eq!(vec![4, 5, 6, 7], read_indexes(&mut store, 4..=7).await.unwrap());
            let excluded_start = (Bound::Excluded(4), Bound::Included(6));
            assert_eq!(vec![5, 6], read_indexes(&mut store, excluded_start).await.unwrap());
            let both_excluded = (Bound::Excluded(4), Bound::Excluded(6));
            assert_eq!(vec![5], read_indexes(&mut store, both_excluded).await.unwrap());
            assert_eq!(vec![8, 9, 10], read_indexes(&mut store, 8..100).await.unwrap());
            assert_eq!(all, read_indexes(&mut store, ..).await.unwrap());
            assert_eq!(none, read_indexes(&mut store, 5..5).await.unwrap(), "empty range");
            assert_eq!(none, read_indexes(&mut store, ..0).await.unwrap(), "ends before 0");
            assert_eq!(
                none,
                read_indexes(&mut store, 11..).await.unwrap(),
                "after the last entry"
            );
            assert_eq!(
                none,
                read_indexes(&mut store, 20..30).await.unwrap(),
                "after the last entry"
            );
        }

        tracing::info!("--- bounds at u64::MAX do not overflow");
        {
            assert_eq!(all, read_indexes(&mut store, 0..=u64::MAX).await.unwrap());
            assert_eq!(all, read_indexes(&mut store, ..=u64::MAX).await.unwrap());
            assert_eq!(none, read_indexes(&mut store, u64::MAX..=u64::MAX).await.unwrap());
            let after_max = (Bound::Excluded(u64::MAX), Bound::Unbounded);
            assert_eq!(none, read_indexes(&mut store, after_max).await.unwrap());
            let after_max_to_max = (Bound::Excluded(u64::MAX), Bound::Included(u64::MAX));
            assert_eq!(none, read_indexes(&mut store, after_max_to_max).await.unwrap());
        }

        tracing::info!("--- purge through 2: an upper bound at u64::MAX reads 3..=10");
        {
            store.purge(log_id::<TypeConfig>(1, 1, 2)).await.unwrap();
            let rest: Vec<u64> = (3..=10).collect();
            assert_eq!(rest, read_indexes(&mut store, 0..=u64::MAX).await.unwrap());
            assert_eq!(none, read_indexes(&mut store, 0..=2).await.unwrap(), "purged entries");
        }
    });
}

/// `raft_log` reads with an exclusive end, which cannot include index `u64::MAX`: a read that
/// includes an entry stored there returns an error rather than leaving the entry out.
#[test]
fn test_try_get_log_entries_at_max_index() {
    TypeConfig::run(async {
        let (_temp_dir, mut store) = open_store();
        let max = u64::MAX;

        tracing::info!("--- store entries {}..={}", max - 1, max);
        append(&mut store, [max - 1, max]).await;

        tracing::info!("--- a range that stops before {} reads the entry before it", max);
        {
            assert_eq!(vec![max - 1], read_indexes(&mut store, max - 1..max).await.unwrap());
        }

        tracing::info!("--- a range that includes the entry at {} returns an error", max);
        {
            for res in [
                read_indexes(&mut store, ..).await,
                read_indexes(&mut store, ..=max).await,
                read_indexes(&mut store, max..).await,
            ] {
                let err = res.unwrap_err();
                assert_eq!(io::ErrorKind::Unsupported, err.kind(), "{}", err);
            }
        }
    });
}
