//! A log store and a state machine in memory, for the unit tests of this crate.
//!
//! A store crate cannot serve here: it depends on `openraft`, so its types would come from another
//! build of this crate.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::ops::RangeBounds;
use std::sync::Arc;
use std::sync::Mutex;

use futures_util::Stream;
use futures_util::TryStreamExt;

use crate::OptionalSend;
use crate::StorageError;
use crate::engine::testing::UTConfig;
use crate::storage::AppliedState;
use crate::storage::EntryResponder;
use crate::storage::IOFlushed;
use crate::storage::LogState;
use crate::storage::RaftLogReader;
use crate::storage::RaftLogStorage;
use crate::storage::RaftSnapshotBuilder;
use crate::storage::RaftStateMachine;
use crate::testing::log::StoreBuilder;
use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::SnapshotOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::type_config::alias::VoteOf;

type C = UTConfig;

#[derive(Default)]
pub(crate) struct LogData {
    pub(crate) vote: Option<VoteOf<C>>,
    pub(crate) committed: Option<LogIdOf<C>>,
    pub(crate) last_purged_log_id: Option<LogIdOf<C>>,
    pub(crate) entries: BTreeMap<u64, EntryOf<C>>,
}

/// A log store in memory. Its clones share one log.
#[derive(Clone, Default)]
pub(crate) struct MemLog(pub(crate) Arc<Mutex<LogData>>);

impl RaftLogReader<C> for MemLog {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<EntryOf<C>>, io::Error>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        let log = self.0.lock().unwrap();
        Ok(log.entries.range(range).map(|(_, entry)| entry.clone()).collect())
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, io::Error> {
        Ok(self.0.lock().unwrap().vote)
    }
}

impl RaftLogStorage<C> for MemLog {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error> {
        let log = self.0.lock().unwrap();
        let last_log_id = log.entries.last_key_value().map(|(_, entry)| entry.log_id());
        Ok(LogState {
            last_purged_log_id: log.last_purged_log_id,
            last_log_id: last_log_id.or(log.last_purged_log_id),
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<C>) -> Result<(), io::Error> {
        self.0.lock().unwrap().vote = Some(*vote);
        Ok(())
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        self.0.lock().unwrap().committed = committed;
        Ok(())
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<C>>, io::Error> {
        Ok(self.0.lock().unwrap().committed)
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        {
            let mut log = self.0.lock().unwrap();
            for entry in entries {
                log.entries.insert(entry.index(), entry);
            }
        }
        callback.io_completed(Ok(()));
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        let start = last_log_id.map_or(0, |log_id| log_id.index() + 1);
        self.0.lock().unwrap().entries.retain(|index, _| *index < start);
        Ok(())
    }

    async fn purge(&mut self, log_id: LogIdOf<C>) -> Result<(), io::Error> {
        let mut log = self.0.lock().unwrap();
        log.entries.retain(|index, _| *index > log_id.index());
        log.last_purged_log_id = Some(log_id);
        Ok(())
    }
}

/// What the state machine stores, which is also its snapshot data.
#[derive(Clone, Debug, Default)]
pub(crate) struct SmData {
    pub(crate) last_applied: Option<LogIdOf<C>>,
    pub(crate) last_membership: StoredMembershipOf<C>,
}

#[derive(Default)]
pub(crate) struct SmState {
    pub(crate) data: SmData,
    pub(crate) snapshot: Option<(SnapshotMetaOf<C>, SmData)>,
    /// How many times `install_snapshot()` was called.
    pub(crate) installs: usize,
}

/// A state machine in memory. Its clones share one state.
#[derive(Clone, Default)]
pub(crate) struct MemStateMachine(pub(crate) Arc<Mutex<SmState>>);

impl RaftSnapshotBuilder<C> for MemStateMachine {
    type SnapshotData = SmData;

    async fn build_snapshot(&mut self) -> Result<SnapshotOf<C, SmData>, io::Error> {
        let mut sm = self.0.lock().unwrap();
        let meta = SnapshotMetaOf::<C> {
            last_log_id: sm.data.last_applied,
            last_membership: sm.data.last_membership.clone(),
            last_timestamp: Default::default(),
        };
        let data = sm.data.clone();
        sm.snapshot = Some((meta.clone(), data.clone()));
        Ok(SnapshotOf::<C, SmData> { meta, snapshot: data })
    }
}

impl RaftStateMachine<C> for MemStateMachine {
    type SnapshotData = SmData;
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<C>, io::Error> {
        let sm = self.0.lock().unwrap();
        let last_applied = sm.data.last_applied.map(|log_id| AtLogPositionOf::<C, ()>::new(log_id, ()));
        Ok(AppliedState {
            last_applied,
            last_membership: sm.data.last_membership.clone().try_into_entry(Default::default())?,
        })
    }

    async fn apply<S>(&mut self, mut entries: S) -> Result<(), io::Error>
    where S: Stream<Item = Result<EntryResponder<C>, io::Error>> + Unpin + OptionalSend {
        while let Some((entry, responder)) = entries.try_next().await? {
            {
                let mut sm = self.0.lock().unwrap();
                sm.data.last_applied = Some(entry.log_id());
                if let Some(membership) = entry.get_membership() {
                    sm.data.last_membership = StoredMembershipOf::<C>::new(Some(entry.log_id()), membership);
                }
            }
            if let Some(responder) = responder {
                responder.send(());
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(&mut self, meta: &SnapshotMetaOf<C>, snapshot: SmData) -> Result<(), io::Error> {
        let mut sm = self.0.lock().unwrap();
        sm.data = snapshot.clone();
        sm.snapshot = Some((meta.clone(), snapshot));
        sm.installs += 1;
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<C, SmData>>, io::Error> {
        let sm = self.0.lock().unwrap();
        Ok(sm.snapshot.clone().map(|(meta, snapshot)| SnapshotOf::<C, SmData> { meta, snapshot }))
    }
}

pub(crate) struct MemStoreBuilder;

impl StoreBuilder<C, MemLog, MemStateMachine> for MemStoreBuilder {
    async fn build(&self) -> Result<((), MemLog, MemStateMachine), StorageError<C>> {
        Ok(((), MemLog::default(), MemStateMachine::default()))
    }
}
