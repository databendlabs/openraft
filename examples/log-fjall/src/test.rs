use std::sync::Arc;
use std::sync::mpsc;

use openraft::RaftLogReader;
use openraft::StorageError;
use openraft::Vote;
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

use crate::FjallLogStore;
use crate::run_flush_worker;

/// Builds a `FjallLogStore` in a fresh temporary directory.
///
/// The directory is returned as the guard `G`, so it lives as long as the test
/// and is removed after it.
struct FjallStoreBuilder {}

impl StoreBuilder<TypeConfig, FjallLogStore<TypeConfig>, Arc<MemStateMachine>, TempDir> for FjallStoreBuilder {
    async fn build(
        &self,
    ) -> Result<(TempDir, FjallLogStore<TypeConfig>, Arc<MemStateMachine>), StorageError<TypeConfig>> {
        let temp_dir = TempDir::new().map_err(|e| StorageError::write(TypeConfig::err_from_error(&e)))?;

        let log_store =
            FjallLogStore::open(temp_dir.path()).map_err(|e| StorageError::write(TypeConfig::err_from_error(&e)))?;

        let sm = Arc::new(MemStateMachine::new(BlockConfig::default()));

        Ok((temp_dir, log_store, sm))
    }

    async fn reopen(
        &self,
        temp_dir: &TempDir,
        log_store: FjallLogStore<TypeConfig>,
    ) -> Result<FjallLogStore<TypeConfig>, StorageError<TypeConfig>> {
        drop(log_store);
        FjallLogStore::open(temp_dir.path()).map_err(|e| StorageError::read(TypeConfig::err_from_error(&e)))
    }
}

#[test]
fn test_fjall_log_store() {
    TypeConfig::run(async {
        Suite::test_all(FjallStoreBuilder {}).await.unwrap();
    });
}

#[test]
fn test_reopen_reads_back_vote_and_logs() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let vote = Vote::new(1, 2);

        tracing::info!("--- write a vote and 5 entries, purge 2 of them, truncate 1, then close");
        {
            let mut store = FjallLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            store.save_vote(&vote).await.unwrap();

            let (tx, rx) = TypeConfig::oneshot();
            let entries = (1..=5).map(|index| blank_ent::<TypeConfig>(1, 2, index));
            store.append(entries, IOFlushed::signal(tx)).await.unwrap();
            rx.await.unwrap().unwrap();

            store.purge(log_id::<TypeConfig>(1, 2, 2)).await.unwrap();
            store.truncate_after(Some(log_id::<TypeConfig>(1, 2, 4))).await.unwrap();
        }

        tracing::info!("--- reopen: everything written before closing is read back");
        {
            let mut store = FjallLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            assert_eq!(Some(vote), store.read_vote().await.unwrap());

            let state = store.get_log_state().await.unwrap();
            assert_eq!(Some(log_id::<TypeConfig>(1, 2, 2)), state.last_purged_log_id);
            assert_eq!(Some(log_id::<TypeConfig>(1, 2, 4)), state.last_log_id);

            let entries = store.try_get_log_entries(..).await.unwrap();
            assert_eq!(
                vec![3, 4],
                entries.iter().map(|entry| entry.index()).collect::<Vec<_>>()
            );
        }
    });
}

/// Appends through the store and a clone of it overlap, and each is acknowledged once its entry is
/// durable, so a reopened store reads every acknowledged entry back.
#[test]
fn test_overlapping_appends_are_acknowledged_and_durable() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let n = 64;

        tracing::info!(
            n,
            "--- append n entries one per call, alternating between two clones, then wait for every callback"
        );
        {
            let mut store = FjallLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            let mut clone = store.clone();

            let mut flushed = Vec::new();
            for index in 1..=n {
                let (tx, rx) = TypeConfig::oneshot();
                let target = if index % 2 == 0 { &mut store } else { &mut clone };
                target.append([blank_ent::<TypeConfig>(1, 2, index)], IOFlushed::signal(tx)).await.unwrap();
                flushed.push(rx);
            }

            for rx in flushed {
                rx.await.unwrap().unwrap();
            }
        }

        tracing::info!(n, "--- reopen: every acknowledged entry is read back");
        {
            let mut store = FjallLogStore::<TypeConfig>::open(temp_dir.path()).unwrap();
            let entries = store.try_get_log_entries(..).await.unwrap();
            assert_eq!(
                (1..=n).collect::<Vec<_>>(),
                entries.iter().map(|entry| entry.index()).collect::<Vec<_>>()
            );
        }
    });
}

/// The flush thread syncs once for all the callbacks that wait when the sync starts, and reports
/// that sync's result, success or failure, to each of them.
#[test]
fn test_flush_worker_reports_one_sync_to_every_waiting_callback() {
    TypeConfig::run(async {
        tracing::info!("--- 3 callbacks wait and the sync succeeds: one sync, every callback gets Ok");
        {
            let (flush_tx, flush_rx) = mpsc::channel();
            let mut flushed = Vec::new();
            for _ in 0..3 {
                let (tx, rx) = TypeConfig::oneshot();
                flush_tx.send(IOFlushed::<TypeConfig>::signal(tx)).unwrap();
                flushed.push(rx);
            }
            drop(flush_tx);

            let mut syncs = 0;
            run_flush_worker(flush_rx, || {
                syncs += 1;
                Ok(())
            });
            assert_eq!(1, syncs);

            for rx in flushed {
                rx.await.unwrap().unwrap();
            }
        }

        tracing::info!("--- 2 callbacks wait and the sync fails: one sync, every callback gets the error");
        {
            let (flush_tx, flush_rx) = mpsc::channel();
            let mut flushed = Vec::new();
            for _ in 0..2 {
                let (tx, rx) = TypeConfig::oneshot();
                flush_tx.send(IOFlushed::<TypeConfig>::signal(tx)).unwrap();
                flushed.push(rx);
            }
            drop(flush_tx);

            let mut syncs = 0;
            run_flush_worker(flush_rx, || {
                syncs += 1;
                Err(fjall::Error::Poisoned)
            });
            assert_eq!(1, syncs);

            for rx in flushed {
                let err = rx.await.unwrap().unwrap_err();
                assert!(
                    err.to_string().contains("Poisoned"),
                    "the callback must get the sync error: {err}"
                );
            }
        }
    });
}
