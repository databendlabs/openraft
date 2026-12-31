//! Read-only inspection of the active state-machine generation.

use std::fs;
use std::io;
use std::marker::PhantomData;
use std::path::Path;

use openraft::RaftTypeConfig;
use openraft::alias::SnapshotMetaOf;
use openraft::storage::AppliedState;
use rocksdb::DB;

use super::active_db;
use crate::RocksSnapshotData;

/// A read-only view of the generation named by `CURRENT`.
///
/// The view is for recovery inspection of a stopped copy. It never creates a generation, updates
/// `CURRENT`, removes orphan generations, or writes RocksDB metadata.
#[openraft::macros::since(version = "0.10.3", change = "inspect a state-machine generation without writes")]
pub struct RocksStateMachineReadOnly<C>
where C: RaftTypeConfig
{
    generation: RocksSnapshotData,
    db: DB,
    _p: PhantomData<C>,
}

impl<C> RocksStateMachineReadOnly<C>
where C: RaftTypeConfig
{
    /// Open the generation named by `CURRENT` without changing the store.
    #[openraft::macros::since(version = "0.10.3", change = "open the active state-machine generation read-only")]
    pub fn open<P>(base_dir: P) -> io::Result<Self>
    where P: AsRef<Path> {
        let base_dir = fs::canonicalize(base_dir.as_ref())?;
        let (generation, db) = active_db::open_current_read_only(&base_dir)?;
        Ok(Self {
            generation,
            db,
            _p: PhantomData,
        })
    }

    /// Return the active generation directory named by `CURRENT`.
    #[openraft::macros::since(version = "0.10.3", change = "report the inspected state-machine generation")]
    pub fn generation_path(&self) -> &Path {
        self.generation.db_path()
    }

    /// Read the snapshot metadata persisted in the active generation.
    #[openraft::macros::since(version = "0.10.3", change = "read persisted snapshot metadata without writes")]
    pub fn snapshot_meta(&self) -> io::Result<SnapshotMetaOf<C>> {
        super::read_meta::<C>(&self.db)
    }

    /// Read the applied position and membership persisted in the active generation.
    #[openraft::macros::since(version = "0.10.3", change = "read applied state without writes")]
    pub fn applied_state(&self) -> io::Result<AppliedState<C>> {
        super::read_applied::<C>(&self.db)
    }
}
