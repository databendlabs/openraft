use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::core::sm;
use crate::engine::Command;
use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::StoredMembershipOf;

fn m12() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2}], [])
}

/// A follower with logs 1 through 5 committed and applied, no snapshot, and a policy that purges
/// every log a snapshot includes.
fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.config.max_in_snapshot_log_to_keep = 0;
    eng.config.purge_batch_size = 1;

    eng.state.log_ids = LogIdList::new(None, [log_id(0, 0, 0), log_id(1, 0, 1), log_id(1, 0, 5)]);
    eng.state.update_local_committed(&Some(log_id(1, 0, 5)));
    eng.state.apply_progress_mut().try_update_all(log_id(1, 0, 5));

    eng
}

/// Returns the accepted, submitted, and flushed positions of the snapshot progress.
fn snapshot_progress(eng: &Engine<UTConfig>) -> [Option<LogIdOf<UTConfig>>; 3] {
    let p = &eng.state.io_state().snapshot;
    [p.accepted().cloned(), p.submitted().cloned(), p.flushed().cloned()]
}

/// Two builds that complete at the same last log id.
///
/// When no log is applied between two triggers, the second build sees the same applied log as the
/// first, so its completion carries the same metadata. On release-0.9, before commit 253c31c1,
/// RaftCore updated the snapshot I/O state on every completion, and a `debug_assert!` that the new
/// log id is greater panicked. The duplicate completion must clear the build flag and change
/// nothing else.
#[test]
fn test_on_building_snapshot_done_twice_at_same_log_id() -> anyhow::Result<()> {
    let mut eng = eng();

    let snapshot_log_id = log_id(1, 0, 3);
    let meta = SnapshotMetaOf::<UTConfig> {
        last_log_id: Some(snapshot_log_id),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 0, 1)), m12()),
        last_timestamp: Default::default(),
    };

    tracing::info!(
        "--- first build completes at {}: records the snapshot and purges the logs it includes",
        snapshot_log_id
    );
    {
        assert_eq!(true, eng.snapshot_handler().trigger_snapshot());
        assert_eq!(
            vec![Command::from(sm::Command::build_snapshot())],
            eng.output.take_commands()
        );

        eng.on_building_snapshot_done(Some(meta.clone()));

        assert_eq!(false, eng.state.io_state().building_snapshot());
        assert_eq!(meta, eng.state.snapshot_meta);
        assert_eq!([Some(snapshot_log_id); 3], snapshot_progress(&eng));
        assert_eq!(Some(snapshot_log_id), eng.state.purge_upto);
        assert_eq!(
            vec![Command::PurgeLog {
                upto: snapshot_log_id,
                can_postpone: true,
            }],
            eng.output.take_commands()
        );
    }

    tracing::info!(
        "--- second build completes at the same {}: clears the build flag and changes nothing else",
        snapshot_log_id
    );
    {
        assert_eq!(true, eng.snapshot_handler().trigger_snapshot());
        assert_eq!(
            vec![Command::from(sm::Command::build_snapshot())],
            eng.output.take_commands()
        );

        eng.on_building_snapshot_done(Some(meta.clone()));

        assert_eq!(false, eng.state.io_state().building_snapshot());
        assert_eq!(meta, eng.state.snapshot_meta);
        assert_eq!([Some(snapshot_log_id); 3], snapshot_progress(&eng));
        assert_eq!(Some(snapshot_log_id), eng.state.purge_upto);
        assert_eq!(0, eng.output.take_commands().len());
    }

    tracing::info!("--- a later trigger is accepted, because no build is outstanding");
    {
        assert_eq!(true, eng.snapshot_handler().trigger_snapshot());
        assert_eq!(true, eng.state.io_state().building_snapshot());
        assert_eq!(
            vec![Command::from(sm::Command::build_snapshot())],
            eng.output.take_commands()
        );
    }

    Ok(())
}
