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
mod state_machine_data;

pub use state_machine_data::StateMachineData;

pub type LogStore = log_mem::LogStore<TypeConfig>;

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMeta,

    /// The data of the state machine at the time of this snapshot.
    pub data: SnapshotData,
}

/// Defines a state machine for the Raft cluster. This state machine represents a copy of the
/// data for this node. Additionally, it is responsible for storing the last snapshot of the data.
#[openraft::macros::since(
    version = "0.10.3",
    change = "stores Rust state and converts to protobuf only for snapshots"
)]
#[derive(Debug, Default)]
pub struct StateMachineStore {
    /// The Raft state machine.
    pub state_machine: Mutex<StateMachineData>,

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
        let (meta, wire) = {
            let state = self.state_machine.lock().await;
            let meta = SnapshotMeta::new(state.last_applied.clone(), state.last_membership.clone());
            (meta, pb::StateMachineData::from(&*state))
        };
        let data = prost::Message::encode_to_vec(&wire);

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
        Ok(AppliedState {
            last_applied: sm.last_applied.clone(),
            last_membership: sm.last_membership.clone(),
        })
    }

    #[tracing::instrument(level = "trace", skip(self, entries))]
    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        let mut sm = self.state_machine.lock().await;

        while let Some((entry, responder)) = entries.try_next().await? {
            let log_id = entry.log_id();

            tracing::debug!("replicate to sm: {}", log_id);

            sm.last_applied = Some(AtLogPositionOf::<TypeConfig, ()>::new(log_id, ()));

            let value = match entry.payload {
                EntryPayload::Normal(req) => {
                    sm.data.insert(req.key, req.value.clone());
                    Some(req.value)
                }
                EntryPayload::Membership(mem) => {
                    sm.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(log_id, mem));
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
            let state = StateMachineData::decode_snapshot(&new_snapshot.data, meta)?;
            *self.state_machine.lock().await = state;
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
