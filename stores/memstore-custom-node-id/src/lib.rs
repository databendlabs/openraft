#![deny(unused_crate_dependencies)]
#[cfg(test)]
mod test;

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::io::Cursor;
use std::ops::RangeBounds;
use std::sync::Arc;

use futures::Stream;
use openraft::EntryPayload;
use openraft::OptionalSend;
use openraft::Vote;
use openraft::alias::AtLogPositionOf;
use openraft::alias::EntryOf;
use openraft::alias::LogIdOf;
use openraft::alias::MembershipOf;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::IOFlushed;
use openraft::storage::LogState;
use openraft::storage::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftSnapshotBuilder;
use openraft::storage::RaftStateMachine;
use openraft::testing::unstamped_snapshot_fields;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::RwLock;

/// A `NodeId` newtype whose `Display` produces `"Node[N]"` instead of plain `"N"`.
///
/// This is the key difference from the default `u64`-based `NodeId`: it lets the
/// storage test suite be exercised with a non-trivial display format so that any
/// place that accidentally relies on `NodeId` printing as a bare integer is caught.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize
)]
pub struct NodeId(pub u64);

impl std::fmt::Display for NodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Node[{}]", self.0)
    }
}

impl From<u64> for NodeId {
    fn from(v: u64) -> Self {
        NodeId(v)
    }
}

/// Minimal application request type. The storage test suite does not exercise application data.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppReq;

impl std::fmt::Display for AppReq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AppReq")
    }
}

openraft::declare_raft_types!(
    pub TypeConfig:
        D = AppReq,
        R = (),
        NodeId = NodeId,
        Node = (),
        LeaderId = openraft::impls::leader_id_adv::LeaderId<Self::Term, Self::NodeId>,
);

type MemLeaderId = openraft::impls::leader_id_adv::LeaderId<u64, NodeId>;

// ── State machine ────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
struct StateMachine {
    #[serde(default, with = "unstamped_snapshot_fields::log_id")]
    last_applied_log: Option<AtLogPositionOf<TypeConfig, ()>>,
    #[serde(with = "unstamped_snapshot_fields::membership")]
    last_membership: Option<AtLogPositionOf<TypeConfig, MembershipOf<TypeConfig>>>,
}

impl StateMachine {
    /// Return an `InvalidData` error unless this state has the applied log ID and the stored
    /// membership that the snapshot metadata states.
    ///
    /// Installing a snapshot whose data and metadata disagree would make `applied_state()` and
    /// `get_current_snapshot()` describe different states.
    fn check_snapshot_meta(&self, meta: &SnapshotMetaOf<TypeConfig>) -> Result<(), io::Error> {
        if self.last_applied_log.as_ref() != meta.last_log() {
            let message = format!(
                "snapshot data is applied through {:?}, but its metadata states {:?}",
                self.last_applied_log.as_ref().map(|position| &position.log_id),
                meta.last_log_id()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        if self.last_membership.as_ref() != meta.last_membership() {
            let message = format!(
                "snapshot data stores membership {:?}, but its metadata states {:?}",
                self.last_membership,
                meta.last_membership()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        Ok(())
    }
}

pub struct MemStateMachine {
    sm: RwLock<StateMachine>,
    current_snapshot: RwLock<Option<(SnapshotMetaOf<TypeConfig>, Vec<u8>)>>,
}

impl MemStateMachine {
    fn new() -> Self {
        Self {
            sm: RwLock::new(StateMachine::default()),
            current_snapshot: RwLock::new(None),
        }
    }
}

// ── Log store ────────────────────────────────────────────────────────────────

pub struct MemLogStore {
    /// The ID of the last purged log entry.
    ///
    /// Accessed only while `log` is locked: `purge()` changes it and removes the purged entries
    /// under one write lock of `log`, so that `get_log_state()` never reads the marker of one
    /// purge with the entries of another.
    last_purged_log_id: RwLock<Option<LogIdOf<TypeConfig>>>,
    committed: RwLock<Option<LogIdOf<TypeConfig>>>,
    log: RwLock<BTreeMap<u64, String>>,
    vote: RwLock<Option<Vote<MemLeaderId>>>,
}

impl MemLogStore {
    fn new() -> Self {
        Self {
            last_purged_log_id: RwLock::new(None),
            committed: RwLock::new(None),
            log: RwLock::new(BTreeMap::new()),
            vote: RwLock::new(None),
        }
    }
}

pub fn new_mem_store() -> (Arc<MemLogStore>, Arc<MemStateMachine>) {
    (Arc::new(MemLogStore::new()), Arc::new(MemStateMachine::new()))
}

// ── RaftLogReader ────────────────────────────────────────────────────────────

impl RaftLogReader<TypeConfig> for Arc<MemLogStore> {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<EntryOf<TypeConfig>>, io::Error> {
        let log = self.log.read().await;
        log.range(range)
            .map(|(_, s)| serde_json::from_str(s).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)))
            .collect()
    }

    async fn read_vote(&mut self) -> Result<Option<Vote<MemLeaderId>>, io::Error> {
        Ok(*self.vote.read().await)
    }
}

// ── RaftLogStorage ───────────────────────────────────────────────────────────

impl RaftLogStorage<TypeConfig> for Arc<MemLogStore> {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        let log = self.log.read().await;
        let last_purged_log_id = *self.last_purged_log_id.read().await;
        let last_log_id = match log.iter().next_back() {
            None => last_purged_log_id,
            Some((_, s)) => {
                let ent: EntryOf<TypeConfig> =
                    serde_json::from_str(s).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Some(ent.log_id())
            }
        };
        Ok(LogState {
            last_purged_log_id,
            last_log_id,
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote<MemLeaderId>) -> Result<(), io::Error> {
        *self.vote.write().await = Some(*vote);
        Ok(())
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        *self.committed.write().await = committed;
        Ok(())
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<TypeConfig>>, io::Error> {
        Ok(*self.committed.read().await)
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend {
        let mut log = self.log.write().await;
        for entry in entries {
            let s = serde_json::to_string(&entry).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            log.insert(entry.index(), s);
        }
        callback.io_completed(Ok(()));
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        let start = last_log_id.map_or(0, |id| id.index() + 1);
        let mut log = self.log.write().await;
        let keys: Vec<_> = log.range(start..).map(|(k, _)| *k).collect();
        for k in keys {
            log.remove(&k);
        }
        Ok(())
    }

    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        let mut log = self.log.write().await;
        *self.last_purged_log_id.write().await = Some(log_id);
        let keys: Vec<_> = log.range(..=log_id.index()).map(|(k, _)| *k).collect();
        for k in keys {
            log.remove(&k);
        }
        Ok(())
    }
}

// ── RaftSnapshotBuilder ──────────────────────────────────────────────────────

impl RaftSnapshotBuilder<TypeConfig> for Arc<MemStateMachine> {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, Cursor<Vec<u8>>>, io::Error> {
        let sm = self.sm.read().await;
        let data = serde_json::to_vec(&*sm).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let meta = SnapshotMetaOf::<TypeConfig>::new(sm.last_applied_log.clone(), sm.last_membership.clone());

        *self.current_snapshot.write().await = Some((meta.clone(), data.clone()));

        Ok(SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> {
            meta,
            snapshot: Cursor::new(data),
        })
    }
}

// ── RaftStateMachine ─────────────────────────────────────────────────────────

impl RaftStateMachine<TypeConfig> for Arc<MemStateMachine> {
    type SnapshotData = Cursor<Vec<u8>>;

    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
        let sm = self.sm.read().await;
        Ok(AppliedState {
            last_applied: sm.last_applied_log.clone(),
            last_membership: sm.last_membership.clone(),
        })
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        use futures::TryStreamExt;

        let mut sm = self.sm.write().await;
        while let Some((entry, responder)) = entries.try_next().await? {
            sm.last_applied_log = Some(AtLogPositionOf::<TypeConfig, ()>::new(entry.log_id, ()));
            if let EntryPayload::Membership(mem) = entry.payload {
                sm.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(entry.log_id, mem));
            }
            if let Some(r) = responder {
                r.send(());
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<TypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let new_sm: StateMachine =
            serde_json::from_slice(snapshot.get_ref()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        new_sm.check_snapshot_meta(meta)?;
        *self.sm.write().await = new_sm;
        *self.current_snapshot.write().await = Some((meta.clone(), snapshot.into_inner()));
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<TypeConfig, Self::SnapshotData>>, io::Error> {
        Ok(self.current_snapshot.read().await.as_ref().map(
            |(meta, data)| SnapshotOf::<TypeConfig, Self::SnapshotData> {
                meta: meta.clone(),
                snapshot: Cursor::new(data.clone()),
            },
        ))
    }
}
