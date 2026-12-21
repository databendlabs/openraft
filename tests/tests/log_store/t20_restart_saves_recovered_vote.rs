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
use openraft::storage::StorageHelper;
use openraft::type_config::alias::EntryOf;
use openraft::type_config::alias::LogIdOf;
use openraft::type_config::alias::VoteOf;
use openraft_memstore::MemLogStore;
use openraft_memstore::TypeConfig;

use crate::fixtures::ut_harness;

/// A log store whose reads see the OS page cache, while `disk_vote` is the vote that reached disk.
///
/// After a process crash the page cache survives, so a vote `save_vote()` wrote but never made
/// durable can still be read back.
#[derive(Clone)]
struct PageCacheStore {
    cache: Arc<MemLogStore>,
    disk_vote: Arc<Mutex<Option<VoteOf<TypeConfig>>>>,
}

impl RaftLogReader<TypeConfig> for PageCacheStore {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<EntryOf<TypeConfig>>, io::Error>
    where RB: std::ops::RangeBounds<u64> + Clone + std::fmt::Debug + OptionalSend {
        self.cache.clone().try_get_log_entries(range).await
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<TypeConfig>>, io::Error> {
        self.cache.clone().read_vote().await
    }
}

impl RaftLogStorage<TypeConfig> for PageCacheStore {
    type LogReader = Arc<MemLogStore>;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        self.cache.clone().get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.cache.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<TypeConfig>) -> Result<(), io::Error> {
        self.cache.clone().save_vote(vote).await?;
        *self.disk_vote.lock().unwrap() = Some(*vote);
        Ok(())
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend {
        let entries: Vec<_> = entries.into_iter().collect();
        self.cache.clone().append(entries, callback).await
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        self.cache.clone().truncate_after(last_log_id).await
    }

    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        self.cache.clone().purge(log_id).await
    }
}

/// A vote read back on startup may have been written but not persisted before a process crash.
/// Startup must persist it before the engine counts it as flushed: otherwise the node answers a
/// re-sent vote request for it at once, and a later power loss lets it grant the same term again.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn restart_persists_the_vote_read_back() -> Result<()> {
    let (log, mut sm) = openraft_memstore::new_mem_store();
    let vote = Vote::new(1, 1);

    tracing::info!("--- the vote is in the page cache but not on disk, as after a process crash");
    log.clone().save_vote(&vote).await?;
    let mut store = PageCacheStore {
        cache: log,
        disk_vote: Default::default(),
    };

    let initial = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await?;

    assert_eq!(&vote, initial.vote_ref());
    assert_eq!(
        Some(vote),
        *store.disk_vote.lock().unwrap(),
        "startup must persist the vote it read back"
    );

    Ok(())
}
