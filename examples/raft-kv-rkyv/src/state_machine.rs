use std::io;
use std::sync::Arc;

use futures::Stream;
use futures::TryStreamExt;
use openraft::OptionalSend;
use openraft::RaftSnapshotBuilder;
use openraft::alias::AtLogPositionOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::RaftStateMachine;
use tokio::sync::Mutex;

use crate::Snapshot;
use crate::SnapshotMeta;
use crate::StoredMembership;
use crate::TypeConfig;
use crate::archive_buffer::ArchiveBuffer;
use crate::codec::Codec;
use crate::payload::Payload;
use crate::state::State;

/// Volatile applied state and snapshots; restart requires the complete committed log.
#[derive(Clone, Default)]
pub(crate) struct StateMachine {
    state: Arc<Mutex<State>>,
    snapshot: Arc<Mutex<Option<Snapshot>>>,
}

impl StateMachine {
    pub(crate) async fn get(&self, key: &str) -> Option<ArchiveBuffer> {
        self.state.lock().await.values.get(key).cloned()
    }
}

impl RaftSnapshotBuilder<TypeConfig> for StateMachine {
    type SnapshotData = io::Cursor<Vec<u8>>;

    async fn build_snapshot(&mut self) -> io::Result<Snapshot> {
        let state = self.state.lock().await;
        let meta = SnapshotMeta {
            last_log_id: state.last_applied,
            last_membership: state.membership.clone(),
            last_timestamp: Default::default(),
        };
        let bytes = Codec::encode(&*state)?;
        let snapshot = Snapshot {
            meta,
            snapshot: io::Cursor::new(bytes),
        };
        // Keep the snapshot and its view consistent with each other.
        *self.snapshot.lock().await = Some(snapshot.clone());
        Ok(snapshot)
    }
}

impl RaftStateMachine<TypeConfig> for StateMachine {
    type SnapshotData = io::Cursor<Vec<u8>>;
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> io::Result<AppliedState<TypeConfig>> {
        let state = self.state.lock().await;
        let last_applied = state.last_applied.map(|log_id| AtLogPositionOf::<TypeConfig, ()>::new(log_id, ()));
        Ok(AppliedState {
            last_applied,
            last_membership: state.membership.clone().try_into_entry(Default::default())?,
        })
    }

    async fn apply<S>(&mut self, mut entries: S) -> io::Result<()>
    where S: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        let mut state = self.state.lock().await;
        while let Some((entry, responder)) = entries.try_next().await? {
            match entry.payload {
                Payload::Blank => {}
                Payload::Normal(buffer) => {
                    // Only the map key is copied. The value is read in-place from ArchivedCommand;
                    // storing the buffer preserves that representation after apply finishes.
                    let key = buffer.archived().key.as_str().to_owned();
                    state.values.insert(key, buffer);
                }
                Payload::Membership(membership) => {
                    state.membership = StoredMembership::new(Some(entry.log_id), membership);
                }
            }
            state.last_applied = Some(entry.log_id);
            if let Some(responder) = responder {
                responder.send(());
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(&mut self, meta: &SnapshotMeta, snapshot: Self::SnapshotData) -> io::Result<()> {
        let bytes = snapshot.into_inner();
        let state: State = Codec::decode(&bytes)?;
        if state.last_applied != meta.last_log_id || state.membership != meta.last_membership {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "snapshot metadata mismatch"));
        }
        // Take both guards, in the order build_snapshot takes them, before assigning either value,
        // so that a call cancelled while it waits for the snapshot lock changes neither.
        let mut current = self.state.lock().await;
        let mut current_snapshot = self.snapshot.lock().await;
        *current = state;
        *current_snapshot = Some(Snapshot {
            meta: meta.clone(),
            snapshot: io::Cursor::new(bytes),
        });
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> io::Result<Option<Snapshot>> {
        Ok(self.snapshot.lock().await.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::pin::pin;

    use openraft::storage::RaftStateMachine;
    use openraft::vote::RaftLeaderId;

    use super::StateMachine;
    use crate::ArchiveBuffer;
    use crate::CommittedLeaderId;
    use crate::LogId;
    use crate::SnapshotMeta;
    use crate::codec::Codec;
    use crate::state::State;

    #[tokio::test]
    async fn cancelled_install_keeps_state_and_snapshot_paired() -> anyhow::Result<()> {
        let snapshot_at = |index: u64, value: &str| -> io::Result<(SnapshotMeta, Vec<u8>)> {
            let mut state = State {
                last_applied: Some(LogId::new(CommittedLeaderId::new(1, 1), index)),
                ..State::default()
            };
            state.values.insert("key".to_string(), ArchiveBuffer::new("key", value)?);
            let meta = SnapshotMeta {
                last_log_id: state.last_applied,
                last_membership: state.membership.clone(),
                last_timestamp: Default::default(),
            };
            Ok((meta, Codec::encode(&state)?))
        };
        let (old_meta, old_bytes) = snapshot_at(1, "old")?;
        let (new_meta, new_bytes) = snapshot_at(2, "new")?;
        let mut sm = StateMachine::default();

        tracing::info!(
            index = 1,
            "install the old snapshot so that state and snapshot have an old value"
        );
        sm.install_snapshot(&old_meta, io::Cursor::new(old_bytes)).await?;

        tracing::info!(
            index = 2,
            "cancel an install while it waits for the snapshot lock that a reader holds"
        );
        {
            let reader = sm.snapshot.lock().await;
            let mut installer = sm.clone();
            {
                let mut install = pin!(installer.install_snapshot(&new_meta, io::Cursor::new(new_bytes.clone())));
                assert!(futures::poll!(install.as_mut()).is_pending());
            }
            assert_eq!(Some(&old_meta), reader.as_ref().map(|s| &s.meta));
        }

        tracing::info!(
            index = 1,
            "verify the cancelled install left the old state and snapshot"
        );
        let previous = {
            assert_eq!("old", sm.get("key").await.unwrap().archived().value.as_str());
            assert_eq!(
                old_meta.last_log_id,
                sm.applied_state().await?.last_applied.map(|entry| entry.log_id)
            );
            let previous = sm.get_current_snapshot().await?.unwrap();
            assert_eq!(old_meta, previous.meta);
            previous
        };

        tracing::info!(index = 2, "complete the install and verify the new state and snapshot");
        {
            sm.install_snapshot(&new_meta, io::Cursor::new(new_bytes.clone())).await?;
            assert_eq!("new", sm.get("key").await.unwrap().archived().value.as_str());
            assert_eq!(
                new_meta.last_log_id,
                sm.applied_state().await?.last_applied.map(|entry| entry.log_id)
            );
            let current = sm.get_current_snapshot().await?.unwrap();
            assert_eq!(new_meta, current.meta);
            assert_eq!(new_bytes, current.snapshot.into_inner());

            let previous: State = Codec::decode(previous.snapshot.get_ref())?;
            assert_eq!("old", previous.values["key"].archived().value.as_str());
        }
        Ok(())
    }
}
