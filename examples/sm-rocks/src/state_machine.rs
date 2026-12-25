//! RocksDB-backed state machine implementation.

pub(crate) mod active_db;

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use futures::Stream;
use futures::TryStreamExt;
use openraft::EntryPayload;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::alias::AtLogPositionOf;
use openraft::alias::EntryPayloadOf;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::alias::StoredMembershipOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::RaftStateMachine;
use openraft::type_config::TypeConfigExt;
use rocksdb::DB;
use rocksdb::WriteOptions;
use serde::Deserialize;
use serde::Serialize;

use self::active_db::ActiveDb;
use crate::RocksSnapshotBuilder;
use crate::RocksSnapshotData;

/// State machine backed by RocksDB for full persistence.
///
/// Application data lives in the `sm_data` column family and metadata in `sm_meta`.
/// Every database is a generation directory under `base_dir`: the active writable database,
/// checkpoints captured for snapshots, and checkpoints received from a leader. The `CURRENT`
/// file names the active generation. Installing a snapshot switches `CURRENT` to a writable
/// copy of the received checkpoint instead of rewriting keys.
#[derive(Debug)]
pub struct RocksStateMachine<C>
where C: RaftTypeConfig
{
    /// Directory holding `CURRENT` and every generation.
    base_dir: PathBuf,

    /// The active writable generation, shared with the blocking tasks that write and
    /// checkpoint it.
    active: Arc<ActiveDb>,

    /// The newest snapshot built or installed since startup.
    current_snapshot: Option<SnapshotOf<C, RocksSnapshotData>>,

    /// Set while a snapshot installation waits for its blocking job.
    ///
    /// Dropping the installation leaves it set: the job keeps running and may point `CURRENT`
    /// at the new generation while `active` still holds the previous one, so every later call
    /// fails until the state machine is reopened.
    installing: bool,
}

impl<C> RocksStateMachine<C>
where C: RaftTypeConfig
{
    /// Open the state machine stored under `base_dir`, creating it when absent.
    ///
    /// The log store lives in the `log-rocks` crate and is opened separately.
    pub fn open<P>(base_dir: P) -> Result<Self, io::Error>
    where P: AsRef<Path> {
        fs::create_dir_all(base_dir.as_ref())?;
        // Generation directories created by tempfile are absolute. Use the same path form
        // during startup cleanup so a relative base never makes the active generation look stale.
        let base_dir = fs::canonicalize(base_dir.as_ref())?;
        let active = ActiveDb::open_or_create(&base_dir)?;

        Ok(Self {
            base_dir,
            active,
            current_snapshot: None,
            installing: false,
        })
    }

    /// Read the value stored under `key`.
    pub fn get(&self, key: &str) -> io::Result<Option<types_kv::VersionedValue>> {
        self.check_not_fenced()?;
        read_value(self.active.db(), key)
    }

    /// Read the complete logical application state.
    pub fn data(&self) -> io::Result<BTreeMap<String, types_kv::VersionedValue>> {
        self.check_not_fenced()?;
        let db = self.active.db();
        let data = column_family(db, "sm_data")?;
        let mut result = BTreeMap::new();
        for item in db.iterator_cf(data, rocksdb::IteratorMode::Start) {
            let (key, value) = item.map_err(io::Error::other)?;
            let key = String::from_utf8(key.to_vec()).map_err(io::Error::other)?;
            let value = deserialize(&value)?;
            result.insert(key, value);
        }
        Ok(result)
    }

    #[cfg(test)]
    fn get_meta(&self) -> io::Result<SnapshotMetaOf<C>> {
        self.check_not_fenced()?;
        read_meta::<C>(self.active.db())
    }

    /// Fail when a dropped snapshot installation may have selected another generation.
    fn check_not_fenced(&self) -> io::Result<()> {
        if self.installing {
            return Err(io::Error::other(
                "a dropped snapshot installation may have changed CURRENT; reopen the state machine",
            ));
        }
        Ok(())
    }

    /// Capture a checkpoint of the active database on a blocking thread.
    async fn checkpoint_active_db(&self) -> io::Result<SnapshotOf<C, RocksSnapshotData>> {
        self.check_not_fenced()?;
        let active = Arc::clone(&self.active);
        let base_dir = self.base_dir.clone();
        C::spawn_blocking(move || checkpoint_snapshot::<C>(active.db(), &base_dir)).await?
    }
}

impl<C> RaftStateMachine<C> for RocksStateMachine<C>
where C: RaftTypeConfig<D = types_kv::Request, R = types_kv::Response, Payload = EntryPayloadOf<C>>
{
    type SnapshotData = RocksSnapshotData;

    type SnapshotBuilder = RocksSnapshotBuilder<C>;

    async fn applied_state(&mut self) -> io::Result<AppliedState<C>> {
        self.check_not_fenced()?;
        read_applied::<C>(self.active.db())
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<C>, io::Error>> + Unpin + OptionalSend {
        self.check_not_fenced()?;
        let db = self.active.db();
        let mut batch = rocksdb::WriteBatch::default();
        let mut last_applied_log = None;
        let mut last_timestamp = read_timestamp::<C>(db, "last_timestamp")?;
        let mut last_membership = None;
        let mut pending_values = BTreeMap::<String, types_kv::VersionedValue>::new();
        let mut responses = Vec::new();

        while let Some((entry, responder)) = entries.try_next().await? {
            tracing::debug!(%entry.log_id, "replicate to sm");

            // Look the handle up per entry: `ColumnFamily` is not `Sync`, so holding it across
            // the `await` in the loop head would make this future `!Send`.
            let cf_data = column_family(db, "sm_data")?;
            let version = entry.log_id().index();
            last_applied_log = Some(entry.log_id());
            if last_timestamp < entry.timestamp {
                last_timestamp = entry.timestamp.clone();
            }

            let put = match entry.payload {
                EntryPayload::Blank => None,
                EntryPayload::Normal(ref req) => match req {
                    types_kv::Request::Set { key, value } => Some((key, value)),
                    types_kv::Request::CompareAndSet {
                        key,
                        expected_version,
                        value,
                    } => {
                        let current = if let Some(current) = pending_values.get(key) {
                            Some(current.clone())
                        } else {
                            read_value(db, key)?
                        };

                        if current.is_some_and(|current| current.version == *expected_version) {
                            Some((key, value))
                        } else {
                            None
                        }
                    }
                },
                EntryPayload::Membership(ref mem) => {
                    let membership = StoredMembershipOf::<C>::new(Some(entry.log_id), mem.clone());
                    last_membership = Some((membership, entry.timestamp));
                    None
                }
            };

            let response = match put {
                Some((key, value)) => {
                    let versioned_value = types_kv::VersionedValue {
                        value: value.clone(),
                        version,
                    };

                    batch.put_cf(cf_data, key.as_bytes(), serialize(&versioned_value)?);
                    pending_values.insert(key.clone(), versioned_value);
                    types_kv::Response::new(value.clone(), version)
                }
                None => types_kv::Response::none(),
            };

            if let Some(responder) = responder {
                responses.push((responder, response));
            }
        }

        let cf_meta = column_family(db, "sm_meta")?;

        if let Some(ref log_id) = last_applied_log {
            batch.put_cf(cf_meta, "last_applied_log", serialize(log_id)?);
            if last_timestamp != C::Timestamp::default() {
                batch.put_cf(cf_meta, "last_timestamp", serialize(&last_timestamp)?);
            }
        }

        if let Some((membership, timestamp)) = last_membership {
            batch.put_cf(cf_meta, "last_membership", serialize(&membership)?);
            if timestamp != C::Timestamp::default() {
                batch.put_cf(cf_meta, "last_membership_timestamp", serialize(&timestamp)?);
            } else if std::any::TypeId::of::<C::Timestamp>() != std::any::TypeId::of::<openraft::impls::NoTimestamp>() {
                batch.delete_cf(cf_meta, "last_membership_timestamp");
            }
        }

        // Persist data and metadata atomically before acknowledging the applied entries.
        let active = Arc::clone(&self.active);
        C::spawn_blocking(move || {
            let mut write_options = WriteOptions::default();
            write_options.set_sync(true);
            #[cfg(test)]
            fault::check(active.db_path().parent().unwrap(), "before_apply_commit")?;
            active.db().write_opt(batch, &write_options).map_err(io::Error::other)?;
            #[cfg(test)]
            fault::check(active.db_path().parent().unwrap(), "after_apply_commit")?;
            Ok::<_, io::Error>(())
        })
        .await??;

        // Only send responses after the write is durable.
        for (responder, response) in responses {
            responder.send(response);
        }

        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        let prepared = self.checkpoint_active_db().await;
        if let Ok(snapshot) = &prepared {
            self.current_snapshot = Some(snapshot.clone());
        }
        RocksSnapshotBuilder::new(prepared)
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<C>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        self.check_not_fenced()?;
        let base_dir = self.base_dir.clone();
        let received = snapshot.clone();
        let expected = meta.clone();

        // Prepare, verify, and select the candidate on one blocking thread, so a slow sync does
        // not stall the executor. The previous generation stays live and retained until the
        // job returns; the flag fences this state machine if the installation is dropped first.
        self.installing = true;
        let published = C::spawn_blocking(move || publish_snapshot::<C>(&base_dir, &received, &expected)).await;
        self.installing = false;
        let candidate = published??;

        self.active.mark_for_removal();
        self.active = candidate;

        self.current_snapshot = Some(SnapshotOf::<C, RocksSnapshotData> {
            meta: meta.clone(),
            snapshot,
        });
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<C, Self::SnapshotData>>, io::Error> {
        self.check_not_fenced()?;
        Ok(self.current_snapshot.clone())
    }
}

/// Open a writable copy of `snapshot` as a new generation, check that it holds `meta`, and
/// durably point `CURRENT` at it.
///
/// It copies a checkpoint and syncs files, so it runs on a blocking thread. An error after
/// `CURRENT` was replaced keeps the candidate on disk, beside the previous generation, for
/// startup to resolve.
fn publish_snapshot<C>(
    base_dir: &Path,
    snapshot: &RocksSnapshotData,
    meta: &SnapshotMetaOf<C>,
) -> io::Result<Arc<ActiveDb>>
where
    C: RaftTypeConfig,
{
    let candidate = ActiveDb::from_snapshot(base_dir, snapshot)?;

    let stored_meta = read_meta::<C>(candidate.db())?;
    if &stored_meta != meta {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "snapshot metadata does not match its database",
        ));
    }

    candidate.make_current(base_dir)?;
    Ok(candidate)
}

/// Capture a checkpoint of `db` and describe it with the metadata `db` holds.
///
/// The caller holds `&mut` on the state machine, so nothing writes between the two steps.
fn checkpoint_snapshot<C>(db: &DB, base_dir: &Path) -> io::Result<SnapshotOf<C, RocksSnapshotData>>
where C: RaftTypeConfig {
    let meta = read_meta::<C>(db)?;
    let snapshot = RocksSnapshotData::checkpoint(db, base_dir)?;

    Ok(SnapshotOf::<C, RocksSnapshotData> { meta, snapshot })
}

fn column_family<'a>(db: &'a DB, name: &str) -> io::Result<&'a rocksdb::ColumnFamily> {
    db.cf_handle(name).ok_or_else(|| io::Error::other(format!("column family `{name}` not found")))
}

fn read_value(db: &DB, key: &str) -> io::Result<Option<types_kv::VersionedValue>> {
    let cf_data = column_family(db, "sm_data")?;
    let bytes = db.get_cf(cf_data, key.as_bytes()).map_err(io::Error::other)?;
    bytes.map(|bytes| deserialize(&bytes)).transpose()
}

fn read_meta<C>(db: &DB) -> io::Result<SnapshotMetaOf<C>>
where C: RaftTypeConfig {
    let applied = read_applied::<C>(db)?;
    Ok(SnapshotMetaOf::<C>::new(applied.last_applied, applied.last_membership))
}

fn read_applied<C>(db: &DB) -> io::Result<AppliedState<C>>
where C: RaftTypeConfig {
    let cf = column_family(db, "sm_meta")?;
    let last_log_id = db
        .get_cf(cf, "last_applied_log")
        .map_err(io::Error::other)?
        .map(|bytes| deserialize(&bytes))
        .transpose()?;
    let last_membership: StoredMembershipOf<C> = db
        .get_cf(cf, "last_membership")
        .map_err(io::Error::other)?
        .map(|bytes| deserialize(&bytes))
        .transpose()?
        .unwrap_or_default();
    let timestamp = read_timestamp::<C>(db, "last_timestamp")?;
    let last_applied = last_log_id.map(|log_id| AtLogPositionOf::<C, ()> {
        log_id,
        payload: (),
        timestamp,
    });
    let timestamp = read_timestamp::<C>(db, "last_membership_timestamp")?;
    Ok(AppliedState {
        last_applied,
        last_membership: last_membership.try_into_entry(timestamp)?,
    })
}

fn read_timestamp<C>(db: &DB, key: &str) -> io::Result<C::Timestamp>
where C: RaftTypeConfig {
    if std::any::TypeId::of::<C::Timestamp>() == std::any::TypeId::of::<openraft::impls::NoTimestamp>() {
        return Ok(Default::default());
    }
    let cf = column_family(db, "sm_meta")?;
    let bytes = db.get_cf(cf, key).map_err(io::Error::other)?;
    Ok(bytes.as_deref().map(deserialize).transpose()?.unwrap_or_default())
}

fn serialize<T>(value: &T) -> io::Result<Vec<u8>>
where T: Serialize {
    serde_json::to_vec(value).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn deserialize<T>(bytes: &[u8]) -> io::Result<T>
where T: for<'de> Deserialize<'de> {
    serde_json::from_slice(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod queue_transport;
#[cfg(test)]
mod state_machine_test;

#[cfg(test)]
mod application_test;

#[cfg(test)]
pub(crate) mod fault;
#[cfg(test)]
mod recovery_test;
