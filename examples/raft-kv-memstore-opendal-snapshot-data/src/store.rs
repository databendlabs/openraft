use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use futures::Stream;
use futures::TryStreamExt;
use futures::lock::Mutex;
use opendal::Operator;
use openraft::OptionalSend;
use openraft::RaftSnapshotBuilder;
use openraft::alias::AtLogPositionOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::RaftStateMachine;
use serde::Deserialize;
use serde::Serialize;

use crate::decode_buffer;
use crate::encode;
use crate::typ::*;

pub type LogStore = log_mem::LogStore<TypeConfig>;

#[derive(Debug)]
pub struct StoredSnapshot {
    pub meta: SnapshotMeta,

    /// The data of the state machine at the time of this snapshot.
    pub data: SnapshotData,
}

/// Data contained in the Raft state machine.
///
/// Note that we are using `serde` to serialize the
/// `data`, which has a implementation to be serialized. Note that for this test we set both the key
/// and value as String, but you could set any type of value that has the serialization impl.
#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct StateMachineData {
    pub last_applied: Option<LogId>,

    pub last_membership: StoredMembership,

    /// Application data.
    pub data: BTreeMap<String, types_kv::VersionedValue>,
}

/// Defines a state machine for the Raft cluster. This state machine represents a copy of the
/// data for this node. Additionally, it is responsible for storing the last snapshot of the data.
#[derive(Debug)]
pub struct StateMachineStore {
    /// The Raft state machine.
    pub state_machine: Mutex<StateMachineData>,

    storage: Operator,

    /// The last received snapshot.
    current_snapshot: StdMutex<Option<StoredSnapshot>>,
}

impl StateMachineStore {
    pub fn new(storage: Operator) -> Self {
        Self {
            state_machine: Mutex::new(StateMachineData::default()),
            storage,
            current_snapshot: StdMutex::new(None),
        }
    }
}

impl RaftSnapshotBuilder<TypeConfig> for Arc<StateMachineStore> {
    type SnapshotData = SnapshotData;

    #[tracing::instrument(level = "trace", skip(self))]
    async fn build_snapshot(&mut self) -> Result<Snapshot, io::Error> {
        let data;
        let last_applied_log;
        let last_membership;

        {
            // Serialize the data of the state machine.
            let state_machine = self.state_machine.lock().await.clone();

            last_applied_log = state_machine.last_applied;
            last_membership = state_machine.last_membership.clone();
            data = state_machine;
        }

        // Generate a unique path to store the snapshot at.
        // Users can design their own logic for this like using uuid.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let snapshot_filename = if let Some(last) = last_applied_log {
            format!("{}-{}-{}", last.committed_leader_id(), last.index(), nanos)
        } else {
            format!("--{}", nanos)
        };

        // Save the snapshot to the storage.
        self.storage
            .write(&snapshot_filename, encode(&data))
            .await
            .map_err(|e| storage_error("write", &snapshot_filename, e))?;

        let meta = SnapshotMeta {
            last_log_id: last_applied_log,
            last_membership,
            last_timestamp: Default::default(),
        };

        let snapshot = StoredSnapshot {
            meta: meta.clone(),
            data: snapshot_filename.clone(),
        };

        {
            let mut current_snapshot = self.current_snapshot.lock().unwrap();
            // A newer snapshot may have been installed while this upload was in flight.
            if current_snapshot.as_ref().is_none_or(|current| current.meta.last_log_id < meta.last_log_id) {
                *current_snapshot = Some(snapshot);
            }
        }

        Ok(Snapshot {
            meta,
            snapshot: snapshot_filename,
        })
    }
}

impl RaftStateMachine<TypeConfig> for Arc<StateMachineStore> {
    type SnapshotData = crate::SnapshotData;

    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
        let state_machine = self.state_machine.lock().await;
        let last_applied = state_machine.last_applied.map(|log_id| AtLogPositionOf::<TypeConfig, ()>::new(log_id, ()));
        let last_membership = state_machine.last_membership.clone().try_into_entry(Default::default())?;
        Ok(AppliedState {
            last_applied,
            last_membership,
        })
    }

    #[tracing::instrument(level = "trace", skip(self, entries))]
    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        let mut sm = self.state_machine.lock().await;

        while let Some((entry, responder)) = entries.try_next().await? {
            tracing::debug!(%entry.log_id, "replicate to sm");

            let version = entry.log_id.index();
            sm.last_applied = Some(entry.log_id);

            let response = match entry.payload {
                EntryPayload::Blank => types_kv::Response::none(),
                EntryPayload::Normal(ref req) => match req {
                    types_kv::Request::Set { key, value, .. } => {
                        sm.data.insert(key.clone(), types_kv::VersionedValue {
                            value: value.clone(),
                            version,
                        });
                        types_kv::Response::new(value.clone(), version)
                    }
                    types_kv::Request::CompareAndSet {
                        key,
                        expected_version,
                        value,
                    } => {
                        let matches = sm.data.get(key).is_some_and(|current| current.version == *expected_version);

                        if matches {
                            sm.data.insert(key.clone(), types_kv::VersionedValue {
                                value: value.clone(),
                                version,
                            });
                            types_kv::Response::new(value.clone(), version)
                        } else {
                            types_kv::Response::none()
                        }
                    }
                },
                EntryPayload::Membership(ref mem) => {
                    sm.last_membership = StoredMembership::new(Some(entry.log_id), mem.clone());
                    types_kv::Response::none()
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
        tracing::info!("install snapshot");

        let new_snapshot = StoredSnapshot {
            meta: meta.clone(),
            data: snapshot,
        };

        // Update the state machine.
        {
            let path = &new_snapshot.data;
            let bs = self.storage.read(path).await.map_err(|e| storage_error("read", path, e))?;
            let updated_state_machine: StateMachineData = decode_buffer(bs).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("decode snapshot object {}: {}", path, e),
                )
            })?;
            check_snapshot_meta(path, &updated_state_machine, meta)?;

            let mut state_machine = self.state_machine.lock().await;
            *state_machine = updated_state_machine;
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

/// Return an `io::Error` for a failed OpenDAL `operation` on the snapshot object at `path`.
///
/// It keeps the `io::ErrorKind` that OpenDAL maps its error to, such as `NotFound` for a missing
/// object, and names the operation and the object in the message.
fn storage_error(operation: &str, path: &str, err: opendal::Error) -> io::Error {
    let err = io::Error::from(err);
    io::Error::new(err.kind(), format!("{} snapshot object {}: {}", operation, path, err))
}

/// Return an `InvalidData` error unless the state decoded from the snapshot object at `path` has
/// the applied log ID and the stored membership that the snapshot metadata states.
///
/// `build_snapshot()` derives both from the state it uploads. Installing an object whose state and
/// metadata disagree would make `applied_state()` and `get_current_snapshot()` describe different
/// states.
fn check_snapshot_meta(path: &str, state: &StateMachineData, meta: &SnapshotMeta) -> Result<(), io::Error> {
    if state.last_applied != meta.last_log_id {
        let message = format!(
            "snapshot object {} is applied through {:?}, but its metadata states {:?}",
            path, state.last_applied, meta.last_log_id
        );
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }

    if state.last_membership != meta.last_membership {
        let message = format!(
            "snapshot object {} stores membership {}, but its metadata states {}",
            path, state.last_membership, meta.last_membership
        );
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io;
    use std::sync::Arc;

    use maplit::btreeset;
    use opendal::Operator;
    use openraft::storage::RaftStateMachine;
    use openraft::testing::log_id;
    use openraft::type_config::TypeConfigExt;

    use super::StateMachineData;
    use super::StateMachineStore;
    use crate::TypeConfig;
    use crate::encode;
    use crate::typ::Membership;
    use crate::typ::SnapshotMeta;
    use crate::typ::StoredMembership;

    /// Upload to `path` the JSON image of a state that has applied the logs through `index`, and
    /// return the snapshot metadata that describes it.
    async fn upload_image(op: &Operator, path: &str, index: u64, value: &str) -> SnapshotMeta {
        let last_log_id = log_id::<TypeConfig>(1, 1, index);
        let state = StateMachineData {
            last_applied: Some(last_log_id),
            last_membership: StoredMembership::default(),
            data: [("key".to_string(), types_kv::VersionedValue {
                value: value.to_string(),
                version: index,
            })]
            .into(),
        };
        op.write(path, encode(&state)).await.unwrap();

        SnapshotMeta {
            last_log_id: Some(last_log_id),
            last_membership: StoredMembership::default(),
            last_timestamp: Default::default(),
        }
    }

    /// An installation whose object is missing, is not a state image, or disagrees with the
    /// metadata on the applied log ID or the stored membership, fails with the cause, and keeps the
    /// installed state and the selected snapshot.
    #[test]
    fn install_snapshot_with_bad_object_keeps_installed_snapshot() {
        TypeConfig::run(async {
            let op = Operator::via_iter(opendal::Scheme::Memory, HashMap::<String, String>::default()).unwrap();
            let mut sm = Arc::new(StateMachineStore::new(op.clone()));
            let meta_10 = upload_image(&op, "at-10", 10, "v10").await;
            let meta_20 = upload_image(&op, "at-20", 20, "v20").await;
            op.write("not-json", "not a state image").await.unwrap();

            tracing::info!("--- install snapshot 10, which the failed installations must keep");
            let installed_10 = {
                sm.install_snapshot(&meta_10, "at-10".to_string()).await.unwrap();
                sm.state_machine.lock().await.data.clone()
            };

            let failures = [
                ("a missing object", "missing", meta_20.clone(), io::ErrorKind::NotFound),
                (
                    "an object that is not JSON",
                    "not-json",
                    meta_20.clone(),
                    io::ErrorKind::InvalidData,
                ),
                (
                    "an image applied through 20 with metadata applied through 21",
                    "at-20",
                    SnapshotMeta {
                        last_log_id: Some(log_id::<TypeConfig>(1, 1, 21)),
                        ..meta_20.clone()
                    },
                    io::ErrorKind::InvalidData,
                ),
                (
                    "an image with metadata of another membership config",
                    "at-20",
                    SnapshotMeta {
                        last_membership: StoredMembership::new(
                            None,
                            Membership::new_with_defaults(vec![btreeset! {1, 2, 3}], []),
                        ),
                        ..meta_20.clone()
                    },
                    io::ErrorKind::InvalidData,
                ),
            ];

            for (desc, path, meta, kind) in failures {
                tracing::info!("--- install {} at {}: it fails with {:?}", desc, path, kind);
                {
                    let err = sm.install_snapshot(&meta, path.to_string()).await.unwrap_err();
                    assert_eq!(kind, err.kind(), "{desc}: {err}");
                    assert!(err.to_string().contains(path), "{desc}: {err}");

                    let applied = sm.applied_state().await.unwrap();
                    assert_eq!(meta_10.last_log_id, applied.last_applied.map(|entry| entry.log_id));
                    assert_eq!(
                        meta_10.last_membership.clone().try_into_entry(Default::default()).unwrap(),
                        applied.last_membership
                    );
                    assert_eq!(installed_10, sm.state_machine.lock().await.data);

                    let current = sm.get_current_snapshot().await.unwrap().unwrap();
                    assert_eq!(meta_10, current.meta);
                    assert_eq!("at-10", current.snapshot);
                }
            }

            tracing::info!("--- install snapshot 20 with matching metadata: it replaces snapshot 10");
            {
                sm.install_snapshot(&meta_20, "at-20".to_string()).await.unwrap();

                let applied = sm.applied_state().await.unwrap();
                assert_eq!(meta_20.last_log_id, applied.last_applied.map(|entry| entry.log_id));
                assert_eq!(
                    meta_20.last_membership.clone().try_into_entry(Default::default()).unwrap(),
                    applied.last_membership
                );

                let current = sm.get_current_snapshot().await.unwrap().unwrap();
                assert_eq!(meta_20, current.meta);
                assert_eq!("at-20", current.snapshot);
            }
        });
    }
}
