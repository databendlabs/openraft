use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::engine::Engine;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::storage::AtLogPosition;
use crate::type_config::alias::SnapshotMetaOf;

fn m12() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2}], [])
}

fn m1234() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2,3,4}], [])
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.state.snapshot_meta = SnapshotMetaOf::<UTConfig>::new(
        Some(AtLogPosition::new(log_id(2, 1, 2), ())),
        Some(AtLogPosition::new(log_id(1, 1, 1), m12())),
    );
    eng
}

#[test]
fn test_update_snapshot_no_update() {
    let membership = AtLogPosition::new(log_id(1, 1, 1), m1234());
    let equal =
        SnapshotMetaOf::<UTConfig>::new(Some(AtLogPosition::new(log_id(2, 1, 2), ())), Some(membership.clone()));
    // Such as a local build that completes after a newer snapshot from the Leader was recorded.
    let older = SnapshotMetaOf::<UTConfig>::new(Some(AtLogPosition::new(log_id(1, 1, 1), ())), Some(membership));

    for (case, meta) in [("equal", equal), ("older", older)] {
        let mut eng = eng();
        let initial = eng.state.snapshot_meta.clone();

        tracing::info!(case, %meta, "--- a snapshot not newer than last_log_id (2,1,2) leaves the metadata unchanged");
        {
            let got = eng.snapshot_handler().update_snapshot(meta);

            assert_eq!(false, got, "{case} last_log_id");
            assert_eq!(initial, eng.state.snapshot_meta, "{case} last_log_id");
            assert_eq!(0, eng.output.take_commands().len(), "{case} last_log_id");
        }
    }
}

#[test]
fn test_update_snapshot_updated() {
    // snapshot will be updated to a new one with greater `last_log_id`.
    let mut eng = eng();

    let meta = SnapshotMetaOf::<UTConfig>::new(
        Some(AtLogPosition::new(log_id(2, 1, 3), ())),
        Some(AtLogPosition::new(log_id(2, 1, 2), m1234())),
    );
    let got = eng.snapshot_handler().update_snapshot(meta.clone());

    assert_eq!(true, got);
    assert_eq!(meta, eng.state.snapshot_meta);
    assert_eq!(0, eng.output.take_commands().len());
}
