use std::fmt::Debug;
use std::io;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use futures::Stream;
use futures::TryStreamExt;
use futures::lock::Mutex;
use openraft::EntryPayload;
use openraft::OptionalSend;
use openraft::RaftSnapshotBuilder;
use openraft::alias::AtLogPositionOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::RaftStateMachine;

use crate::protobuf as pb;
use crate::protobuf::Response;
use crate::typ::*;

#[cfg(test)]
mod snapshot_test;

pub type LogStore = log_mem::LogStore<TypeConfig>;

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMeta,

    /// The data of the state machine at the time of this snapshot.
    pub data: SnapshotData,
}

/// Defines a state machine for the Raft cluster. This state machine represents a copy of the
/// data for this node. Additionally, it is responsible for storing the last snapshot of the data.
#[derive(Debug, Default)]
pub struct StateMachineStore {
    /// The Raft state machine.
    pub state_machine: Mutex<pb::StateMachineData>,

    /// The last received snapshot.
    current_snapshot: StdMutex<Option<StoredSnapshot>>,

    /// Holds a build after it captures the state machine and before it publishes its snapshot.
    #[cfg(test)]
    publish_gate: snapshot_test::PublishGate,
}

impl RaftSnapshotBuilder<TypeConfig> for Arc<StateMachineStore> {
    type SnapshotData = SnapshotData;

    #[tracing::instrument(level = "trace", skip(self))]
    async fn build_snapshot(&mut self) -> Result<Snapshot, io::Error> {
        let data;
        let last_applied: Option<LogId>;
        let last_membership;

        {
            // Serialize the data of the state machine.
            let state_machine = self.state_machine.lock().await.clone();

            last_applied = state_machine.last_applied.map(From::from);
            let last_membership_log_id = state_machine.last_membership_log_id.map(|log_id| log_id.into());
            let membership = Membership::try_from(state_machine.last_membership.clone().unwrap_or_default())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            last_membership = StoredMembership::new(last_membership_log_id, membership);

            data = prost::Message::encode_to_vec(&state_machine);
        }

        let meta = SnapshotMeta::from_applied_state(last_applied, last_membership)?;

        let stored = StoredSnapshot {
            meta: meta.clone(),
            data: data.clone(),
        };

        #[cfg(test)]
        self.publish_gate.wait().await;

        // Emulation of storing snapshot locally
        {
            let mut current_snapshot = self.current_snapshot.lock().unwrap();

            // Another runtime worker may have installed a newer snapshot after the state machine
            // lock was released. Compare under the lock that installation takes to select its
            // snapshot, so that no installation lands between the comparison and the selection.
            let newer_selected = current_snapshot
                .as_ref()
                .is_some_and(|current| current.meta.last_log_id().cloned() > meta.last_log_id().cloned());

            if newer_selected {
                tracing::info!(
                    "a newer snapshot is selected, keep it instead of the built one: {}",
                    meta
                );
            } else {
                *current_snapshot = Some(stored);
            }
        }

        Ok(Snapshot { meta, snapshot: data })
    }
}

impl RaftStateMachine<TypeConfig> for Arc<StateMachineStore> {
    type SnapshotData = crate::SnapshotData;

    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
        let sm = self.state_machine.lock().await;

        let last_applied = sm.last_applied.map(|log_id| AtLogPositionOf::<TypeConfig, ()>::new(log_id.into(), ()));

        let mem = StoredMembership::new(
            sm.last_membership_log_id.map(|x| x.into()),
            Membership::try_from(sm.last_membership.clone().unwrap_or_default())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        );

        Ok(AppliedState {
            last_applied,
            last_membership: mem.try_into_entry(Default::default())?,
        })
    }

    #[tracing::instrument(level = "trace", skip(self, entries))]
    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        let mut sm = self.state_machine.lock().await;

        while let Some((entry, responder)) = entries.try_next().await? {
            let log_id = entry.log_id();

            tracing::debug!("replicate to sm: {}", log_id);

            sm.last_applied = Some(log_id.into());

            let value = match entry.payload {
                EntryPayload::Normal(req) => {
                    sm.data.insert(req.key, req.value.clone());
                    Some(req.value)
                }
                EntryPayload::Membership(mem) => {
                    sm.last_membership_log_id = Some(log_id.into());
                    sm.last_membership = Some(mem.into());
                    None
                }
                EntryPayload::Blank => None,
            };

            if let Some(responder) = responder {
                responder.send(Response { value });
            }
        }
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self, snapshot))]
    async fn install_snapshot(&mut self, meta: &SnapshotMeta, snapshot: SnapshotData) -> Result<(), io::Error> {
        tracing::info!("install snapshot");

        let new_snapshot = StoredSnapshot {
            meta: meta.clone(),
            data: snapshot,
        };

        // Update the state machine.
        {
            let d: pb::StateMachineData = prost::Message::decode(new_snapshot.data.as_ref())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            check_snapshot_meta(&d, meta)?;

            let mut state_machine = self.state_machine.lock().await;
            *state_machine = d;
        }

        // Update current snapshot.
        let mut current_snapshot = self.current_snapshot.lock().unwrap();
        *current_snapshot = Some(new_snapshot);
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot>, io::Error> {
        match &*self.current_snapshot.lock().unwrap() {
            Some(snapshot) => {
                let data = snapshot.data.clone();
                Ok(Some(Snapshot {
                    meta: snapshot.meta.clone(),
                    snapshot: data,
                }))
            }
            None => Ok(None),
        }
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

/// Return an `InvalidData` error unless the decoded snapshot state has a valid membership and
/// agrees with the snapshot metadata on the applied log ID and the stored membership.
///
/// Both are derived from the state as `build_snapshot()` derives them. Installing a snapshot whose
/// data and metadata disagree would make `applied_state()` and `get_current_snapshot()` describe
/// different states.
pub(crate) fn check_snapshot_meta(state: &pb::StateMachineData, meta: &SnapshotMeta) -> Result<(), io::Error> {
    let last_applied: Option<LogId> = state.last_applied.map(From::from);
    if last_applied != meta.last_log_id().cloned() {
        let message = format!(
            "snapshot data is applied through {:?}, but its metadata states {:?}",
            last_applied,
            meta.last_log_id().cloned()
        );
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }

    let last_membership = StoredMembership::new(
        state.last_membership_log_id.map(From::from),
        Membership::try_from(state.last_membership.clone().unwrap_or_default())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
    );
    if last_membership != meta.stored_membership() {
        let message = format!(
            "snapshot data stores membership {}, but its metadata states {}",
            last_membership,
            meta.stored_membership()
        );
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    Ok(())
}
