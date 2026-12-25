use super::Snapshot;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::storage::AtLogPosition;
use crate::type_config::alias::SnapshotMetaOf;

#[test]
fn test_display() {
    let meta = SnapshotMetaOf::<UTConfig>::new(Some(AtLogPosition::new(log_id(1, 2, 3), ())), None);
    let snapshot = Snapshot::new(meta.clone(), ());
    assert_eq!(format!("Snapshot{{meta: {}}}", meta), snapshot.to_string());
}
