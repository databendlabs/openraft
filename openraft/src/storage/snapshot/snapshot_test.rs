use super::Snapshot;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::alias::SnapshotMetaOf;

#[test]
fn test_display() {
    let meta = SnapshotMetaOf::<UTConfig> {
        last_log_id: Some(log_id(1, 2, 3)),
        ..Default::default()
    };
    let snapshot = Snapshot::new(meta.clone(), ());
    assert_eq!(format!("Snapshot{{meta: {}}}", meta), snapshot.to_string());
}
