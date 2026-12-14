use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::engine::Engine;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::StoredMembershipOf;

fn m12() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2}], [])
}

fn m1234() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2,3,4}], [])
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.state.snapshot_meta = SnapshotMetaOf::<UTConfig> {
        last_log_id: Some(log_id(2, 1, 2)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m12()),
        last_timestamp: Default::default(),
    };
    eng
}

#[test]
fn test_update_snapshot_no_update() -> anyhow::Result<()> {
    let equal = SnapshotMetaOf::<UTConfig> {
        last_log_id: Some(log_id(2, 1, 2)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m1234()),
        last_timestamp: Default::default(),
    };
    // Such as a local build that completes after a newer snapshot from the Leader was recorded.
    let older = SnapshotMetaOf::<UTConfig> {
        last_log_id: Some(log_id(1, 1, 1)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m1234()),
        last_timestamp: Default::default(),
    };

    for (case, meta) in [("equal", equal), ("older", older)] {
        let mut eng = eng();

        tracing::info!(case, %meta, "--- a snapshot not newer than last_log_id (2,1,2) leaves the metadata unchanged");
        {
            let got = eng.snapshot_handler().update_snapshot(meta);

            assert_eq!(false, got, "{case} last_log_id");
            assert_eq!(
                SnapshotMetaOf::<UTConfig> {
                    last_log_id: Some(log_id(2, 1, 2)),
                    last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m12()),
                    last_timestamp: Default::default(),
                },
                eng.state.snapshot_meta,
                "{case} last_log_id"
            );
            assert_eq!(0, eng.output.take_commands().len(), "{case} last_log_id");
        }
    }

    Ok(())
}

#[test]
fn test_update_snapshot_updated() -> anyhow::Result<()> {
    // snapshot will be updated to a new one with greater `last_log_id`.
    let mut eng = eng();

    let got = eng.snapshot_handler().update_snapshot(SnapshotMetaOf::<UTConfig> {
        last_log_id: Some(log_id(2, 1, 3)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(2, 1, 2)), m1234()),
        last_timestamp: Default::default(),
    });

    assert_eq!(true, got);

    assert_eq!(
        SnapshotMetaOf::<UTConfig> {
            last_log_id: Some(log_id(2, 1, 3)),
            last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(2, 1, 2)), m1234()),
            last_timestamp: Default::default(),
        },
        eng.state.snapshot_meta
    );

    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}
