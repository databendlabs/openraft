//! The writable state-machine database and the `CURRENT` file that names its generation.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use rocksdb::ColumnFamilyDescriptor;
use rocksdb::DB;
use rocksdb::Options;
use tempfile::NamedTempFile;

use crate::RocksSnapshotData;
use crate::snapshot::GENERATION_DIR_PREFIX;

/// Holds the directory name of the active generation, like RocksDB's own `CURRENT` file
/// names its manifest.
pub(crate) const CURRENT_FILE: &str = "CURRENT";

/// The open writable database of the active generation.
#[derive(Debug)]
pub(crate) struct ActiveDb {
    db: DB,

    /// The generation directory, held by the same handle type a snapshot carries.
    generation: RocksSnapshotData,
}

impl ActiveDb {
    /// Open the generation named by `CURRENT`, or create the first one, then remove every other
    /// generation left behind by an earlier process.
    ///
    /// When `CURRENT` names anything other than a generation directory of `base_dir`, return
    /// `InvalidData` before opening or removing anything.
    pub(crate) fn open_or_create(base_dir: &Path) -> io::Result<Arc<Self>> {
        fs::create_dir_all(base_dir)?;
        let active = match read_current(base_dir)? {
            Some(path) => Self::open(RocksSnapshotData::existing(path), &Options::default())?,
            None => Self::create_initial(base_dir)?,
        };
        remove_inactive_generations(base_dir, active.db_path())?;
        Ok(active)
    }

    /// Open a writable copy of the snapshot's checkpoint as a new generation.
    pub(crate) fn from_snapshot(base_dir: &Path, snapshot: &RocksSnapshotData) -> io::Result<Arc<Self>> {
        let checkpoint = snapshot.open_read_only()?;
        let copy = RocksSnapshotData::checkpoint(&checkpoint, base_dir)?;
        let candidate = Self::open(copy, &Options::default())?;
        #[cfg(test)]
        super::fault::check(base_dir, "candidate_prepared")?;
        Ok(candidate)
    }

    pub(crate) fn db(&self) -> &DB {
        &self.db
    }

    pub(crate) fn db_path(&self) -> &Path {
        self.generation.db_path()
    }

    /// Durably point `CURRENT` at this generation so that a restart opens it.
    pub(crate) fn make_current(&self, base_dir: &Path) -> io::Result<()> {
        // Make the generation's directory entry durable before `CURRENT` names it, then make
        // the `CURRENT` replacement durable. RocksDB has already synced the generation itself.
        sync_directory(base_dir)?;
        // A rename error or the following sync can leave CURRENT naming this generation.
        // Keep it through unwinding; startup resolves selection and reclaims the other one.
        self.generation.persist();
        #[cfg(test)]
        super::fault::check(base_dir, "before_current_replace")?;
        write_current(base_dir, self.generation.name())?;
        #[cfg(test)]
        super::fault::check(base_dir, "before_current_sync")?;
        sync_directory(base_dir)?;
        #[cfg(test)]
        super::fault::check(base_dir, "after_current_sync")?;
        Ok(())
    }

    pub(crate) fn mark_for_removal(&self) {
        self.generation.mark_for_removal();
    }

    fn create_initial(base_dir: &Path) -> io::Result<Arc<Self>> {
        let generation = RocksSnapshotData::new_empty(base_dir)?;

        let mut options = Options::default();
        options.create_missing_column_families(true);
        options.create_if_missing(true);

        let active = Self::open(generation, &options)?;
        active.make_current(base_dir)?;
        Ok(active)
    }

    fn open(generation: RocksSnapshotData, options: &Options) -> io::Result<Arc<Self>> {
        let descriptors =
            ["sm_meta", "sm_data"].into_iter().map(|name| ColumnFamilyDescriptor::new(name, Options::default()));
        let db = DB::open_cf_descriptors(options, generation.db_path(), descriptors).map_err(io::Error::other)?;
        Ok(Arc::new(Self { db, generation }))
    }
}

/// Open the generation named by `CURRENT` without changing the state-machine directory.
pub(crate) fn open_current_read_only(base_dir: &Path) -> io::Result<(RocksSnapshotData, DB)> {
    let path = read_current(base_dir)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{} is missing", CURRENT_FILE)))?;
    let generation = RocksSnapshotData::existing(path);
    let db = generation.open_read_only()?;
    Ok((generation, db))
}

/// Return the generation directory named by `CURRENT`, or `None` when the file does not exist.
///
/// The record must name a generation that startup cleanup would otherwise remove: a directory,
/// not a link, directly under `base_dir`, with the generation prefix. Cleanup then skips exactly
/// that entry. Any other record is `InvalidData`, so a damaged record neither opens a database
/// outside this store nor lets cleanup remove the generation it should keep.
fn read_current(base_dir: &Path) -> io::Result<Option<PathBuf>> {
    let content = match fs::read_to_string(base_dir.join(CURRENT_FILE)) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let name = content.trim();
    let invalid = |reason: &str| {
        let message = format!("{CURRENT_FILE} in {} {reason}: {name:?}", base_dir.display());
        io::Error::new(io::ErrorKind::InvalidData, message)
    };

    // Accept only a single file name, without a separator, `.`, `..`, or a root. A trailing
    // slash, which `file_name` drops, would also make `symlink_metadata` follow a link.
    let is_file_name = Path::new(name).file_name() == Some(OsStr::new(name));
    if !is_file_name || !name.starts_with(GENERATION_DIR_PREFIX) {
        return Err(invalid("does not hold a generation name"));
    }

    let path = base_dir.join(name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(invalid("names a missing generation")),
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() {
        return Err(invalid("names a file or link instead of a generation directory"));
    }
    Ok(Some(path))
}

/// Replace `CURRENT` atomically by renaming a synced temporary file over it.
fn write_current(base_dir: &Path, name: &str) -> io::Result<()> {
    let mut temporary = NamedTempFile::new_in(base_dir)?;
    writeln!(temporary, "{name}")?;
    temporary.as_file_mut().sync_all()?;
    temporary.persist(base_dir.join(CURRENT_FILE)).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn remove_inactive_generations(base_dir: &Path, active_path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(base_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry.file_name().to_string_lossy().starts_with(GENERATION_DIR_PREFIX)
            && entry.path() != active_path
        {
            #[cfg(test)]
            super::fault::check(base_dir, "before_cleanup")?;
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rocksdb::checkpoint::Checkpoint;
    use tempfile::TempDir;

    use super::*;

    /// List every path under `dir` without following links, so that a removal, or a file that
    /// opening a database creates, changes the result.
    fn tree(dir: &Path) -> BTreeSet<PathBuf> {
        let mut paths = BTreeSet::new();
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                paths.extend(tree(&entry.path()));
            }
            paths.insert(entry.path());
        }
        paths
    }

    #[test]
    fn invalid_current_record_opens_and_removes_nothing() {
        let temp_dir = TempDir::new().unwrap();
        let root = fs::canonicalize(temp_dir.path()).unwrap();
        let base = root.join("store");

        tracing::info!(base = %base.display(), "Create a store with an orphan generation, and another store beside it");
        let (valid_record, active_name, orphan_name, foreign_path) = {
            let active = ActiveDb::open_or_create(&base).unwrap();
            let orphan = RocksSnapshotData::checkpoint(active.db(), &base).unwrap();
            orphan.persist();
            let checkpoint = Checkpoint::new(active.db()).unwrap();
            checkpoint.create_checkpoint(base.join("unprefixed")).unwrap();
            fs::write(base.join(format!("{GENERATION_DIR_PREFIX}file")), "").unwrap();
            let foreign = ActiveDb::open_or_create(&root.join("other")).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(foreign.db_path(), base.join(format!("{GENERATION_DIR_PREFIX}link"))).unwrap();
            let valid_record = fs::read_to_string(base.join(CURRENT_FILE)).unwrap();
            let active_name = active.generation.name().to_string();
            let orphan_name = orphan.name().to_string();
            (valid_record, active_name, orphan_name, foreign.db_path().to_path_buf())
        };
        let foreign_name = foreign_path.file_name().unwrap().to_str().unwrap();

        tracing::info!(active = %active_name, "Reject each record that names no generation of the store");
        {
            let mut records = vec![
                String::new(),
                foreign_path.display().to_string(),
                format!("../other/{foreign_name}"),
                format!("{active_name}/../{orphan_name}"),
                format!("./{orphan_name}"),
                format!("{active_name}\n{orphan_name}\n"),
                "unprefixed".to_string(),
                format!("{GENERATION_DIR_PREFIX}missing"),
                format!("{GENERATION_DIR_PREFIX}file"),
            ];
            if cfg!(unix) {
                records.push(format!("{GENERATION_DIR_PREFIX}link"));
                records.push(format!("{GENERATION_DIR_PREFIX}link/"));
            }
            for record in records {
                fs::write(base.join(CURRENT_FILE), &record).unwrap();
                let before = tree(&root);
                let error = ActiveDb::open_or_create(&base).unwrap_err();
                assert_eq!(io::ErrorKind::InvalidData, error.kind(), "{record:?}: {error}");
                assert_eq!(before, tree(&root), "{record:?}");
                assert_eq!(record, fs::read_to_string(base.join(CURRENT_FILE)).unwrap());
            }
        }

        tracing::info!(active = %active_name, "Restore the record the store wrote, and reclaim the orphan");
        {
            fs::write(base.join(CURRENT_FILE), valid_record).unwrap();
            let active = ActiveDb::open_or_create(&base).unwrap();
            assert_eq!(base.join(&active_name), active.db_path());
            assert!(!base.join(&orphan_name).exists());
            assert!(base.join("unprefixed").is_dir());
            assert!(foreign_path.is_dir());
        }
    }
}
