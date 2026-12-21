use std::io;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::Result;
use openraft::OptionalSend;
use openraft::Vote;
use openraft::storage::IOFlushed;
use openraft::storage::LogState;
use openraft::storage::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftLogStorageExt;
use openraft::storage::StorageHelper;
use openraft::testing::blank_ent;
use openraft::testing::log_id;
use openraft::type_config::alias::EntryOf;
use openraft::type_config::alias::LogIdOf;
use openraft::type_config::alias::VoteOf;
use openraft_memstore::MemLogStore;
use openraft_memstore::TypeConfig;

use crate::fixtures::ut_harness;

/// A write-ahead-log store: reads see the OS page cache, and every fsync makes all earlier writes
/// durable, as a single ordered log file does.
///
/// `disk_last_log` is the last log id that reached disk. After a process crash the page cache
/// survives, so entries that were written but never synced can still be read back.
#[derive(Clone)]
struct WalStore {
    cache: Arc<MemLogStore>,
    disk_last_log: Arc<Mutex<Option<LogIdOf<TypeConfig>>>>,
}

impl WalStore {
    /// Sync the log file: every write so far reaches disk.
    async fn fsync(&self) -> Result<(), io::Error> {
        let last = self.cache.clone().get_log_state().await?.last_log_id;
        *self.disk_last_log.lock().unwrap() = last;
        Ok(())
    }
}

impl RaftLogReader<TypeConfig> for WalStore {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<EntryOf<TypeConfig>>, io::Error>
    where RB: std::ops::RangeBounds<u64> + Clone + std::fmt::Debug + OptionalSend {
        self.cache.clone().try_get_log_entries(range).await
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<TypeConfig>>, io::Error> {
        self.cache.clone().read_vote().await
    }
}

impl RaftLogStorage<TypeConfig> for WalStore {
    type LogReader = Arc<MemLogStore>;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        self.cache.clone().get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.cache.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<TypeConfig>) -> Result<(), io::Error> {
        self.cache.clone().save_vote(vote).await?;
        self.fsync().await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend {
        let entries: Vec<_> = entries.into_iter().collect();
        self.cache.clone().append(entries, IOFlushed::noop()).await?;
        self.fsync().await?;
        callback.io_completed(Ok(()));
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        self.cache.clone().truncate_after(last_log_id).await
    }

    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        self.cache.clone().purge(log_id).await
    }
}

/// Log entries read back on startup may have been written but not persisted before a process
/// crash. A follower acknowledges entries it already holds without writing them again, so they
/// must be on disk once startup returns: otherwise a power loss after the restart drops entries the
/// leader has counted toward a commit.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn restart_makes_the_log_read_back_durable() -> Result<()> {
    let (log, mut sm) = openraft_memstore::new_mem_store();
    let vote = Vote::new_committed(1, 1);

    tracing::info!("--- the vote and entries are in the page cache but not on disk, as after a process crash");
    log.clone().save_vote(&vote).await?;
    log.clone()
        .blocking_append([
            blank_ent::<TypeConfig>(1, 1, 0),
            blank_ent::<TypeConfig>(1, 1, 1),
            blank_ent::<TypeConfig>(1, 1, 2),
        ])
        .await?;
    let mut store = WalStore {
        cache: log,
        disk_last_log: Default::default(),
    };

    StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await?;

    assert_eq!(
        Some(log_id::<TypeConfig>(1, 1, 2)),
        *store.disk_last_log.lock().unwrap(),
        "startup must leave the log it read back on disk"
    );

    Ok(())
}
