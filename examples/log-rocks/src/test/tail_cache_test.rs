use std::sync::Arc;

use futures_util::TryStreamExt;
use openraft::RaftLogReader;
use openraft::StorageError;
use openraft::impls::HotTailCache;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::testing::blank_ent;
use openraft::testing::log::StoreBuilder;
use openraft::testing::log::Suite;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::MemStateMachine;
use openraft_memstore::TypeConfig;
use tempfile::TempDir;

use super::RocksStoreBuilder;
use super::log_id_1;
use crate::RocksLogStore;

type CachedStore = HotTailCache<TypeConfig, RocksLogStore<TypeConfig>>;

struct CachedStoreBuilder;

impl StoreBuilder<TypeConfig, CachedStore, Arc<MemStateMachine>, TempDir> for CachedStoreBuilder {
    async fn build(&self) -> Result<(TempDir, CachedStore, Arc<MemStateMachine>), StorageError<TypeConfig>> {
        let (dir, store, sm) = RocksStoreBuilder {}.build().await?;
        Ok((dir, HotTailCache::new(store, 3), sm))
    }

    async fn reopen(&self, dir: &TempDir, store: CachedStore) -> Result<CachedStore, StorageError<TypeConfig>> {
        drop(store);
        let reopened =
            RocksLogStore::open(dir.path()).map_err(|e| StorageError::read(TypeConfig::err_from_error(&e)))?;
        Ok(HotTailCache::new(reopened, 3))
    }
}

#[test]
fn storage_suite_with_tail_cache() {
    TypeConfig::run(async {
        Suite::test_all(CachedStoreBuilder).await.unwrap();
    });
}

#[test]
fn overlapping_stream_keeps_the_rocksdb_view() {
    TypeConfig::run(async {
        let dir = TempDir::new().unwrap();
        let mut store = HotTailCache::new(RocksLogStore::<TypeConfig>::open(dir.path()).unwrap(), 2);
        let mut reader = store.get_log_reader().await;
        let mut fresh = store.get_log_reader().await;
        let (tx, rx) = TypeConfig::oneshot();
        let entries = (1..=4).map(|index| blank_ent::<TypeConfig>(1, 1, index));
        store.append(entries, IOFlushed::signal(tx)).await.unwrap();
        rx.await.unwrap().unwrap();

        tracing::info!(
            first = 1,
            last = 4,
            "open a stream covering both evicted and cached entries"
        );
        let stream = reader.entries_stream(1..=4).await;

        tracing::info!(index = 2, "replace the tail while a reader holds the old RocksDB view");
        {
            store.truncate_after(Some(log_id_1(1, 2))).await.unwrap();
            let (tx, rx) = TypeConfig::oneshot();
            let entries = (3..=4).map(|index| blank_ent::<TypeConfig>(2, 1, index));
            store.append(entries, IOFlushed::signal(tx)).await.unwrap();
            rx.await.unwrap().unwrap();
        }

        tracing::info!(
            first = 3,
            last = 4,
            "the old stream is unchanged and the new range hits the cache"
        );
        {
            let previous: Vec<_> = stream.map_ok(|entry| entry.log_id()).try_collect().await.unwrap();
            assert_eq!((1..=4).map(|index| log_id_1(1, index)).collect::<Vec<_>>(), previous);
            let logs = fresh.limited_get_log_entries(3, 5).await.unwrap();
            assert_eq!(
                vec![log_id_1(2, 3), log_id_1(2, 4)],
                logs.iter().map(|entry| entry.log_id()).collect::<Vec<_>>()
            );
            assert_eq!(1, fresh.stats().unwrap().limited_get_hits);
        }
    });
}
