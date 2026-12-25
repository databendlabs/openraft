use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Debug;
use std::io;
use std::io::Cursor;
use std::marker::PhantomData;
use std::ops::RangeBounds;
use std::rc::Rc;

use futures::Stream;
use futures::TryStreamExt;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::RaftSnapshotBuilder;
use openraft::alias::AtLogPositionOf;
use openraft::alias::MembershipOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftStateMachine;
use openraft::testing::unstamped_snapshot_fields;
use serde::Deserialize;
use serde::Serialize;

use crate::TypeConfig;
use crate::typ::*;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum Request {
    Set {
        key: String,
        value: String,
        _p: PhantomData<*const ()>,
    },
}

impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Request::Set { key, value, .. } => write!(f, "Set {{ key: {}, value: {} }}", key, value),
        }
    }
}

impl Request {
    pub fn set(key: impl ToString, value: impl ToString) -> Self {
        Self::Set {
            key: key.to_string(),
            value: value.to_string(),
            _p: PhantomData,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Response {
    pub value: Option<String>,
}

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMeta,

    /// The data of the state machine at the time of this snapshot.
    pub data: Vec<u8>,
}

/// Data contained in the Raft state machine.
///
/// Note that we are using `serde` to serialize the
/// `data`, which has a implementation to be serialized. Note that for this test we set both the key
/// and value as String, but you could set any type of value that has the serialization impl.
#[openraft::macros::since(
    version = "0.10.3",
    change = "stores the applied log and membership as `AtLogPosition` values"
)]
#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct StateMachineData {
    #[serde(default, with = "unstamped_snapshot_fields::log_id")]
    pub last_applied: Option<AtLogPositionOf<TypeConfig, ()>>,

    #[serde(with = "unstamped_snapshot_fields::membership")]
    pub last_membership: Option<AtLogPositionOf<TypeConfig, MembershipOf<TypeConfig>>>,

    /// Application data.
    pub data: BTreeMap<String, String>,
}

/// Defines a state machine for the Raft cluster. This state machine represents a copy of the
/// data for this node. Additionally, it is responsible for storing the last snapshot of the data.
#[derive(Debug, Default)]
pub struct StateMachineStore {
    /// The Raft state machine.
    pub state_machine: RefCell<StateMachineData>,

    /// The last received snapshot.
    current_snapshot: RefCell<Option<StoredSnapshot>>,
}

#[derive(Debug, Default)]
pub struct LogStore {
    last_purged_log_id: RefCell<Option<LogId>>,

    /// The Raft log.
    log: RefCell<BTreeMap<u64, Entry>>,

    committed: RefCell<Option<LogId>>,

    /// The current granted vote.
    vote: RefCell<Option<Vote>>,
}

impl RaftLogReader<TypeConfig> for Rc<LogStore> {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry>, io::Error> {
        let log = self.log.borrow();
        let response = log.range(range.clone()).map(|(_, val)| val.clone()).collect::<Vec<_>>();
        Ok(response)
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, io::Error> {
        Ok(*self.vote.borrow())
    }
}

impl RaftSnapshotBuilder<TypeConfig> for Rc<StateMachineStore> {
    type SnapshotData = SnapshotData;

    #[tracing::instrument(level = "trace", skip(self))]
    async fn build_snapshot(&mut self) -> Result<Snapshot, io::Error> {
        let (meta, data) = {
            let state_machine = self.state_machine.borrow();
            let data =
                serde_json::to_vec(&*state_machine).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let meta = SnapshotMeta::new(
                state_machine.last_applied.clone(),
                state_machine.last_membership.clone(),
            );
            (meta, data)
        };

        let snapshot = StoredSnapshot {
            meta: meta.clone(),
            data: data.clone(),
        };

        {
            let mut current_snapshot = self.current_snapshot.borrow_mut();
            *current_snapshot = Some(snapshot);
        }

        Ok(Snapshot {
            meta,
            snapshot: Cursor::new(data),
        })
    }
}

impl RaftStateMachine<TypeConfig> for Rc<StateMachineStore> {
    type SnapshotData = crate::SnapshotData;

    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
        let state_machine = self.state_machine.borrow();
        Ok(AppliedState {
            last_applied: state_machine.last_applied.clone(),
            last_membership: state_machine.last_membership.clone(),
        })
    }

    #[tracing::instrument(level = "trace", skip(self, entries))]
    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        while let Some((entry, responder)) = entries.try_next().await? {
            tracing::debug!(%entry.log_id, "replicate to sm");

            let mut sm = self.state_machine.borrow_mut();

            sm.last_applied = Some(AtLogPositionOf::<TypeConfig, ()>::new(entry.log_id, ()));

            let response = match entry.payload {
                EntryPayload::Blank => Response { value: None },
                EntryPayload::Normal(ref req) => match req {
                    Request::Set { key, value, .. } => {
                        sm.data.insert(key.clone(), value.clone());
                        Response {
                            value: Some(value.clone()),
                        }
                    }
                },
                EntryPayload::Membership(mem) => {
                    sm.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(entry.log_id, mem));
                    Response { value: None }
                }
            };

            if let Some(responder) = responder {
                responder.send(response);
            }
        }
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self, snapshot))]
    async fn install_snapshot(&mut self, meta: &SnapshotMeta, snapshot: SnapshotData) -> Result<(), io::Error> {
        tracing::info!(
            { snapshot_size = snapshot.get_ref().len() },
            "decoding snapshot for installation"
        );

        let new_snapshot = StoredSnapshot {
            meta: meta.clone(),
            data: snapshot.into_inner(),
        };

        // Update the state machine.
        {
            let updated_state_machine: StateMachineData = serde_json::from_slice(&new_snapshot.data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if updated_state_machine.last_applied.as_ref() != meta.last_log()
                || updated_state_machine.last_membership.as_ref() != meta.last_membership()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "snapshot metadata does not match the state machine image",
                ));
            }
            let mut state_machine = self.state_machine.borrow_mut();
            *state_machine = updated_state_machine;
        }

        // Update current snapshot.
        let mut current_snapshot = self.current_snapshot.borrow_mut();
        *current_snapshot = Some(new_snapshot);
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot>, io::Error> {
        match &*self.current_snapshot.borrow() {
            Some(snapshot) => {
                let data = snapshot.data.clone();
                Ok(Some(Snapshot {
                    meta: snapshot.meta.clone(),
                    snapshot: Cursor::new(data),
                }))
            }
            None => Ok(None),
        }
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

impl RaftLogStorage<TypeConfig> for Rc<LogStore> {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState, io::Error> {
        let log = self.log.borrow();
        let last = log.iter().next_back().map(|(_, ent)| ent.log_id);

        let last_purged = *self.last_purged_log_id.borrow();

        let last = match last {
            None => last_purged,
            Some(x) => Some(x),
        };

        Ok(LogState {
            last_purged_log_id: last_purged,
            last_log_id: last,
        })
    }

    async fn save_committed(&mut self, committed: Option<LogId>) -> Result<(), io::Error> {
        let mut c = self.committed.borrow_mut();
        *c = committed;
        Ok(())
    }

    async fn read_committed(&mut self) -> Result<Option<LogId>, io::Error> {
        let committed = self.committed.borrow();
        Ok(*committed)
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn save_vote(&mut self, vote: &Vote) -> Result<(), io::Error> {
        let mut v = self.vote.borrow_mut();
        *v = Some(*vote);
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self, entries, callback))]
    async fn append<I>(&mut self, entries: I, callback: IOFlushed) -> Result<(), io::Error>
    where I: IntoIterator<Item = Entry> {
        // Simple implementation that calls the flush-before-return `append_to_log`.
        {
            let mut log = self.log.borrow_mut();
            for entry in entries {
                log.insert(entry.log_id.index(), entry);
            }
        }
        callback.io_completed(Ok(()));

        Ok(())
    }

    #[tracing::instrument(level = "debug", skip(self))]
    async fn truncate_after(&mut self, last_log_id: Option<LogId>) -> Result<(), io::Error> {
        tracing::debug!("truncate_after: ({:?}, +oo)", last_log_id);

        let start_index = match last_log_id {
            Some(log_id) => log_id.index() + 1,
            None => 0,
        };

        let mut log = self.log.borrow_mut();
        let keys = log.range(start_index..).map(|(k, _v)| *k).collect::<Vec<_>>();
        for key in keys {
            log.remove(&key);
        }

        Ok(())
    }

    #[tracing::instrument(level = "debug", skip(self))]
    async fn purge(&mut self, log_id: LogId) -> Result<(), io::Error> {
        tracing::debug!("delete_log: (-oo, {:?}]", log_id);

        {
            let mut ld = self.last_purged_log_id.borrow_mut();
            assert!(*ld <= Some(log_id));
            *ld = Some(log_id);
        }

        {
            let mut log = self.log.borrow_mut();

            let keys = log.range(..=log_id.index()).map(|(k, _v)| *k).collect::<Vec<_>>();
            for key in keys {
                log.remove(&key);
            }
        }

        Ok(())
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::marker::PhantomData;

    use crate::store::Request;

    #[test]
    fn test_serde() {
        let a = Request::Set {
            key: "foo".to_string(),
            value: "bar".to_string(),
            _p: PhantomData,
        };

        let b = serde_json::to_string(&a).unwrap();
        println!("{}", b);
    }
}
