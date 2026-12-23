use std::ops::DerefMut;
use std::time::Duration;

use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::MembershipState;
use crate::Vote;
use crate::engine::Command;
use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::raft_state::IOState;
use crate::storage::SnapshotMeta;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;

fn m12() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2}], [])
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state
    eng.state.membership_state = MembershipState::new(
        StoredMembershipOf::<UTConfig>::new_arc(Some(log_id(1, 0, 1)), m12()),
        StoredMembershipOf::<UTConfig>::new_arc(Some(log_id(1, 0, 1)), m12()),
    );

    eng.state.log_ids = LogIdList::new(None, [log_id(0, 0, 0)]);
    eng
}

#[test]
fn test_trigger_purge_log_no_snapshot() -> anyhow::Result<()> {
    let mut eng = eng();

    eng.trigger_purge_log(1);

    assert_eq!(None, eng.state.purge_upto, "no snapshot, cannot purge");

    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_trigger_purge_log_already_scheduled() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.snapshot_meta = SnapshotMeta {
        last_log_id: Some(log_id(1, 0, 3)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 0, 1)), m12()),
        last_timestamp: Default::default(),
    };
    eng.state.io_state.apply_progress.try_update_all(log_id(1, 0, 3));
    eng.state.io_state.snapshot.try_update_all(log_id(1, 0, 3));
    eng.state.log_ids = LogIdList::new(Some(log_id(1, 0, 1)), [log_id(1, 0, 10)]);
    eng.state.purge_progress_mut().try_update_all(log_id(1, 0, 1));
    eng.state.purge_upto = Some(log_id(1, 0, 3));

    tracing::info!("--- purge scheduled at 3 is pending, storage purged up to 1: a repeat at 3 issues no purge");
    {
        let log_ids = eng.state.log_ids.clone();
        let purge_progress = eng.state.purge_progress().clone();

        eng.trigger_purge_log(3);

        assert_eq!(
            Some(log_id(1, 0, 3)),
            eng.state.purge_upto,
            "already scheduled, no update"
        );
        assert_eq!(log_ids, eng.state.log_ids, "no purge accepted");
        assert_eq!(&purge_progress, eng.state.purge_progress(), "no purge accepted");
        assert_eq!(0, eng.output.take_commands().len());
    }

    tracing::info!("--- storage purged up to 3: a repeat at 3 still issues no purge");
    {
        eng.state.accept_purge(&log_id(1, 0, 3));
        eng.state.purge_progress_mut().try_update_all(log_id(1, 0, 3));

        eng.trigger_purge_log(3);

        assert_eq!(Some(log_id(1, 0, 3)), eng.state.purge_upto, "already purged, no update");
        assert_eq!(0, eng.output.take_commands().len());
    }

    Ok(())
}

#[test]
fn test_trigger_purge_log_delete_only_in_snapshot_logs() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.snapshot_meta = SnapshotMeta {
        last_log_id: Some(log_id(1, 0, 3)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 0, 1)), m12()),
        last_timestamp: Default::default(),
    };
    eng.state.purge_upto = Some(log_id(1, 0, 2));
    let snapshot_log_id = log_id(1, 0, 3);
    eng.state.io_state.apply_progress.try_update_all(snapshot_log_id);
    eng.state.io_state.snapshot.try_update_all(snapshot_log_id);
    eng.state.purge_progress_mut().try_update_all(log_id(1, 0, 2));
    eng.state.log_ids = LogIdList::new(Some(log_id(1, 0, 2)), [log_id(1, 0, 10)]);

    eng.trigger_purge_log(5);

    assert_eq!(
        Some(log_id(1, 0, 3)),
        eng.state.purge_upto,
        "delete only in snapshot logs"
    );

    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(1, 0, 3),
            can_postpone: true,
        }],
        eng.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_trigger_purge_log_in_used_wont_be_delete() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.snapshot_meta = SnapshotMeta {
        last_log_id: Some(log_id(1, 0, 3)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 0, 1)), m12()),
        last_timestamp: Default::default(),
    };
    eng.state.purge_upto = Some(log_id(1, 0, 2));
    eng.state.purge_progress_mut().try_update_all(log_id(1, 0, 2));
    eng.state.log_ids = LogIdList::new(Some(log_id(1, 0, 2)), [log_id(1, 0, 10)]);
    eng.state.vote = Leased::new(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );

    // Make it a leader and mark the logs are in flight.
    eng.testing_new_leader();
    let l = eng.leader.as_mut().unwrap();
    l.progress
        .update_entry_with(&2, |entry| {
            entry.next_send(eng.state.deref_mut(), 10).unwrap();
        })
        .unwrap();

    eng.trigger_purge_log(5);

    assert_eq!(
        Some(log_id(1, 0, 3)),
        eng.state.purge_upto,
        "delete only in snapshot logs"
    );

    assert_eq!(0, eng.output.take_commands().len(), "in used log won't be deleted");

    Ok(())
}

#[test]
fn test_trigger_purge_log_in_use_not_moved_back_by_snapshot() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.config.max_in_snapshot_log_to_keep = 10;
    eng.config.purge_batch_size = 1;
    eng.state.snapshot_meta = SnapshotMeta {
        last_log_id: Some(log_id(1, 0, 10)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 0, 1)), m12()),
        last_timestamp: Default::default(),
    };
    eng.state.purge_upto = Some(log_id(1, 0, 2));
    eng.state.log_ids = LogIdList::new(Some(log_id(1, 0, 2)), [log_id(1, 0, 20)]);
    let vote = Vote::new_committed(2, 1);
    *eng.state.io_state = IOState::new(
        "0",
        &vote,
        Some(log_id(1, 0, 15)),
        Some(log_id(1, 0, 10)),
        Some(log_id(1, 0, 2)),
    );
    eng.state.vote = Leased::new(UTConfig::<()>::now(), Duration::from_millis(500), vote);

    eng.testing_new_leader();
    let l = eng.leader.as_mut().unwrap();
    l.progress
        .update_entry_with(&2, |entry| {
            entry.next_send(eng.state.deref_mut(), 10).unwrap();
        })
        .unwrap();

    tracing::info!("--- purge up to 10, which replication to node 2 still reads: deferred");
    {
        eng.trigger_purge_log(10);

        assert_eq!(Some(log_id(1, 0, 10)), eng.state.purge_upto);
        assert_eq!(0, eng.output.take_commands().len(), "in used log won't be deleted");
    }

    tracing::info!("--- a snapshot at 15 completes: its policy purge, 15 - max_keep, is below 10");
    {
        eng.on_building_snapshot_done(Some(SnapshotMeta {
            last_log_id: Some(log_id(1, 0, 15)),
            last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 0, 1)), m12()),
            last_timestamp: Default::default(),
        }));

        assert_eq!(
            Some(log_id(1, 0, 10)),
            eng.state.purge_upto,
            "the scheduled purge does not move back"
        );
        assert_eq!(0, eng.output.take_commands().len(), "in used log won't be deleted");
    }

    Ok(())
}

/// A purge up to the index right after the scheduled one moves the schedule forward.
#[test]
fn test_trigger_purge_log_right_after_the_scheduled_purge() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.snapshot_meta = SnapshotMeta {
        last_log_id: Some(log_id(1, 0, 3)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 0, 1)), m12()),
        last_timestamp: Default::default(),
    };
    eng.state.purge_upto = Some(log_id(1, 0, 2));
    let snapshot_log_id = log_id(1, 0, 3);
    eng.state.io_state.apply_progress.try_update_all(snapshot_log_id);
    eng.state.io_state.snapshot.try_update_all(snapshot_log_id);
    eng.state.purge_progress_mut().try_update_all(log_id(1, 0, 2));
    eng.state.log_ids = LogIdList::new(Some(log_id(1, 0, 2)), [log_id(1, 0, 10)]);

    eng.trigger_purge_log(3);

    assert_eq!(Some(log_id(1, 0, 3)), eng.state.purge_upto);
    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(1, 0, 3),
            can_postpone: true,
        }],
        eng.output.take_commands()
    );

    Ok(())
}
