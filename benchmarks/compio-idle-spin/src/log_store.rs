//! An in-memory Raft log that keeps nothing across restarts.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::ops::RangeBounds;
use std::rc::Rc;

use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::storage::IOFlushed;
use openraft::storage::LogState;
use openraft::storage::RaftLogStorage;

use crate::type_config::Entry;
use crate::type_config::LogId;
use crate::type_config::TypeConfig;
use crate::type_config::Vote;

/// The log of one node. Its runtime is single-threaded, so it lives in `RefCell`s; an append
/// completes before `append()` returns.
#[derive(Debug, Default)]
pub struct LogStore {
    last_purged: RefCell<Option<LogId>>,
    log: RefCell<BTreeMap<u64, Entry>>,
    committed: RefCell<Option<LogId>>,
    vote: RefCell<Option<Vote>>,
}

impl RaftLogReader<TypeConfig> for Rc<LogStore> {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<Entry>, io::Error>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        Ok(self.log.borrow().range(range).map(|(_, entry)| entry.clone()).collect())
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, io::Error> {
        Ok(*self.vote.borrow())
    }
}

impl RaftLogStorage<TypeConfig> for Rc<LogStore> {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        let last_purged = *self.last_purged.borrow();
        let last = self.log.borrow().values().next_back().map(|entry| entry.log_id).or(last_purged);
        Ok(LogState {
            last_purged_log_id: last_purged,
            last_log_id: last,
        })
    }

    async fn save_committed(&mut self, committed: Option<LogId>) -> Result<(), io::Error> {
        *self.committed.borrow_mut() = committed;
        Ok(())
    }

    async fn read_committed(&mut self) -> Result<Option<LogId>, io::Error> {
        Ok(*self.committed.borrow())
    }

    async fn save_vote(&mut self, vote: &Vote) -> Result<(), io::Error> {
        *self.vote.borrow_mut() = Some(*vote);
        Ok(())
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where I: IntoIterator<Item = Entry> + OptionalSend {
        let mut log = self.log.borrow_mut();
        for entry in entries {
            log.insert(entry.log_id.index(), entry);
        }
        callback.io_completed(Ok(()));
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogId>) -> Result<(), io::Error> {
        let start = last_log_id.map_or(0, |log_id| log_id.index() + 1);
        self.log.borrow_mut().split_off(&start);
        Ok(())
    }

    async fn purge(&mut self, log_id: LogId) -> Result<(), io::Error> {
        *self.last_purged.borrow_mut() = Some(log_id);
        let mut log = self.log.borrow_mut();
        *log = log.split_off(&(log_id.index() + 1));
        Ok(())
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }
}
