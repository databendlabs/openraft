use std::sync::mpsc;
use std::time::Duration;

use openraft::LogState;
use openraft::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::testing::blank_ent;
use openraft::testing::log::Suite;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;
use rocksdb::WriteBatch;
use tempfile::TempDir;

use super::RocksStoreBuilder;
use super::append;
use super::log_id_1;
use crate::RocksLogStore;
use crate::id_to_bin;

#[test]
fn storage_suite_with_tail_cache() {
    TypeConfig::run(async {
        Suite::test_all(RocksStoreBuilder { cache_entries: 3 }).await.unwrap();
    });
}

#[test]
fn tail_hits_and_whole_range_fallback_before_flush() {
    TypeConfig::run(async {
        let dir = TempDir::new().unwrap();
        let store = RocksLogStore::<TypeConfig>::open_with_tail_cache(dir.path(), 3).unwrap();
        let mut writer = store.clone();
        let mut apply = writer.get_log_reader().await;
        let mut replication = writer.get_log_reader().await;

        tracing::info!(
            first = 1,
            last = 6,
            "write more than the cache can hold, without flushing"
        );
        {
            let entries = (1..=6).map(|i| blank_ent::<TypeConfig>(1, 1, i));
            writer.write_entries(entries).unwrap();
        }

        tracing::info!(
            first = 4,
            last = 6,
            "both existing readers hit the cached suffix before a flush"
        );
        {
            let logs = apply.try_get_log_entries(4..=6).await.unwrap();
            assert_eq!(
                vec![4, 5, 6],
                logs.iter().map(|entry| entry.index()).collect::<Vec<_>>()
            );
            let logs = replication.limited_get_log_entries(4, 7).await.unwrap();
            assert_eq!(
                vec![4, 5, 6],
                logs.iter().map(|entry| entry.index()).collect::<Vec<_>>()
            );
        }

        tracing::info!(index = 3, "an overlapping range and an evicted entry read from RocksDB");
        {
            let logs = replication.limited_get_log_entries(3, 6).await.unwrap();
            assert_eq!(
                vec![3, 4, 5],
                logs.iter().map(|entry| entry.index()).collect::<Vec<_>>()
            );
            let logs = apply.try_get_log_entries(3..=3).await.unwrap();
            assert_eq!(3, logs[0].index());

            let stats = store.tail_cache_stats().unwrap();
            assert_eq!((1, 1), (stats.try_get_hits, stats.try_get_misses));
            assert_eq!((1, 1), (stats.limited_get_hits, stats.limited_get_misses));
        }
    });
}

#[test]
fn cache_tracks_truncation_overwrite_and_purge() {
    TypeConfig::run(async {
        let dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open_with_tail_cache(dir.path(), 4).unwrap();
        let mut old_reader = store.get_log_reader().await;
        append(&mut store, 1, 1..=5).await;

        tracing::info!(
            index = 3,
            "truncate a cached suffix and append a new history at the same indexes"
        );
        {
            store.truncate_after(Some(log_id_1(1, 3))).await.unwrap();
            assert!(old_reader.try_get_log_entries(4..=5).await.unwrap().is_empty());
            append(&mut store, 2, 4..=5).await;
            let entries = old_reader.try_get_log_entries(3..=5).await.unwrap();
            let actual = entries.into_iter().map(|entry| entry.log_id()).collect::<Vec<_>>();
            assert_eq!(vec![log_id_1(1, 3), log_id_1(2, 4), log_id_1(2, 5)], actual);
            assert_eq!(1, store.tail_cache_stats().unwrap().try_get_hits);
        }

        tracing::info!(index = 4, "purge the cached prefix and read across the purge boundary");
        {
            store.purge(log_id_1(2, 4)).await.unwrap();
            let mut reader = store.get_log_reader().await;
            let entries = reader.try_get_log_entries(3..=5).await.unwrap();
            let actual = entries.into_iter().map(|entry| entry.log_id()).collect::<Vec<_>>();
            assert_eq!(vec![log_id_1(2, 5)], actual);
            assert!(old_reader.try_get_log_entries(3..=4).await.unwrap().is_empty());
        }

        tracing::info!(
            index = 10,
            "purge past the tail as on snapshot install, then append at the new tail"
        );
        {
            let upto = log_id_1(3, 10);
            store.purge(upto).await.unwrap();
            let state = store.get_log_state().await.unwrap();
            assert_eq!(
                LogState {
                    last_purged_log_id: Some(upto),
                    last_log_id: Some(upto)
                },
                state
            );
            assert!(old_reader.try_get_log_entries(5..=5).await.unwrap().is_empty());
            append(&mut store, 3, [11]).await;
            let entries = old_reader.limited_get_log_entries(11, 12).await.unwrap();
            assert_eq!(log_id_1(3, 11), entries[0].log_id());
            assert_eq!(1, store.tail_cache_stats().unwrap().limited_get_hits);
        }
    });
}

#[test]
fn reader_falls_back_between_db_write_and_cache_publication() {
    TypeConfig::run(async {
        let dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open_with_tail_cache(dir.path(), 3).unwrap();
        append(&mut store, 1, 1..=3).await;
        let mut reader = store.get_log_reader().await;
        let surviving = vec![log_id_1(1, 1), log_id_1(1, 2)];

        tracing::info!(
            index = 3,
            "pause after RocksDB deletes entry 3 but before the tail advances"
        );
        {
            let mut batch = WriteBatch::default();
            batch.delete_cf(store.cf_logs(), id_to_bin(3));
            let (written, wait_written) = mpsc::channel();
            let (resume, wait_resume) = mpsc::channel();
            let writer = std::thread::spawn(move || {
                let tail = store.tail.as_ref().unwrap();
                tail.truncate_from(3, || {
                    store.write_log_batch(batch)?;
                    written.send(()).unwrap();
                    wait_resume.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                })
                .unwrap();
            });
            wait_written.recv_timeout(Duration::from_secs(5)).unwrap();
            let during_write = reader.limited_get_log_entries(1, 4).await.unwrap();
            resume.send(()).unwrap();
            writer.join().unwrap();

            let actual = during_write.into_iter().map(|entry| entry.log_id()).collect::<Vec<_>>();
            assert_eq!(surviving, actual, "the fallback uses one RocksDB view");
            assert_eq!(1, reader.tail_cache_stats().unwrap().limited_get_misses);
        }

        tracing::info!(
            last = 2,
            "after publication, the shortened tail still serves cache hits"
        );
        {
            let after_write = reader.limited_get_log_entries(1, 3).await.unwrap();
            let actual = after_write.into_iter().map(|entry| entry.log_id()).collect::<Vec<_>>();
            assert_eq!(surviving, actual);
            assert_eq!(1, reader.tail_cache_stats().unwrap().limited_get_hits);
        }
    });
}
