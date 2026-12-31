use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use tempfile::TempDir;

use super::RocksStateMachine;
use super::RocksStateMachineReadOnly;
use crate::TypeConfig;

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
fn read_only_open_does_not_change_current_or_generations() {
    let temp_dir = TempDir::new().unwrap();
    let state_machine = RocksStateMachine::<TypeConfig>::open(temp_dir.path()).unwrap();
    let current_before = fs::read(temp_dir.path().join("CURRENT")).unwrap();
    let tree_before = tree(temp_dir.path());
    drop(state_machine);

    let read_only = RocksStateMachineReadOnly::<TypeConfig>::open(temp_dir.path()).unwrap();
    assert_eq!(
        current_before.as_slice(),
        fs::read(temp_dir.path().join("CURRENT")).unwrap()
    );
    assert_eq!(tree_before, tree(temp_dir.path()));
    assert_eq!(None, read_only.applied_state().unwrap().last_applied);
    drop(read_only);

    assert_eq!(
        current_before.as_slice(),
        fs::read(temp_dir.path().join("CURRENT")).unwrap()
    );
    assert_eq!(tree_before, tree(temp_dir.path()));
}
