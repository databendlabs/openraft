use crate::engine::Command;
use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::raft_state::LogStateReader;

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    // Setup: purged at 2 (leader 2), leader 2's logs at 3-4, leader 4's logs at 5-6
    eng.state.log_ids = LogIdList::new(Some(log_id(2, 1, 2)), vec![log_id(2, 1, 4), log_id(4, 1, 6)]);
    let purged = log_id(2, 1, 2);
    eng.state.io_state.apply_progress.try_update_all(purged);
    eng.state.io_state.snapshot.try_update_all(purged);
    eng.state.purge_progress_mut().try_update_all(purged);
    eng
}

#[test]
fn test_purge_log_already_purged() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    let mut eng = eng();

    let mut lh = eng.log_handler();
    lh.state.purge_upto = Some(log_id(1, 1, 1));
    lh.purge_log();

    assert_eq!(Some(&log_id(2, 1, 2)), lh.state.last_purged_log_id());
    assert_eq!(Some(&log_id(2, 1, 2)), lh.state.log_ids.purged());
    assert_eq!(vec![log_id(2, 1, 4), log_id(4, 1, 6)], lh.state.log_ids.key_log_ids());
    assert_eq!(Some(&log_id(4, 1, 6)), lh.state.last_log_id());

    assert_eq!(0, lh.output.take_commands().len());

    Ok(())
}

#[test]
fn test_purge_log_equal_prev_last_purged() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    let mut eng = eng();

    let mut lh = eng.log_handler();
    lh.state.purge_upto = Some(log_id(2, 1, 2));
    lh.purge_log();

    assert_eq!(Some(&log_id(2, 1, 2)), lh.state.last_purged_log_id());
    assert_eq!(Some(&log_id(2, 1, 2)), lh.state.log_ids.purged());
    assert_eq!(vec![log_id(2, 1, 4), log_id(4, 1, 6)], lh.state.log_ids.key_log_ids());
    assert_eq!(Some(&log_id(4, 1, 6)), lh.state.last_log_id());

    assert_eq!(0, lh.output.take_commands().len());

    Ok(())
}

#[test]
fn test_purge_log_same_leader_as_prev_last_purged() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // Purge to 3 (within leader 2's range)
    let mut eng = eng();

    let mut lh = eng.log_handler();
    lh.state.purge_upto = Some(log_id(2, 1, 3));
    lh.purge_log();

    let expected_accepted = log_id(2, 1, 3);
    let accepted = lh.state.purge_progress().accepted();
    assert_eq!(Some(&expected_accepted), accepted);
    let previously_purged = log_id(2, 1, 2);
    let submitted = lh.state.purge_progress().submitted();
    assert_eq!(Some(&previously_purged), submitted);
    let flushed = lh.state.purge_progress().flushed();
    assert_eq!(Some(&previously_purged), flushed);

    assert_eq!(Some(&log_id(2, 1, 3)), lh.state.last_purged_log_id());
    assert_eq!(Some(&log_id(2, 1, 3)), lh.state.log_ids.purged());
    // key_log_ids still has leader 2's last at 4, leader 4's last at 6
    assert_eq!(vec![log_id(2, 1, 4), log_id(4, 1, 6)], lh.state.log_ids.key_log_ids());
    assert_eq!(Some(&log_id(4, 1, 6)), lh.state.last_log_id());

    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(2, 1, 3),
            can_postpone: true,
        }],
        lh.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_purge_log_to_last_key_log() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // Purge to 4 (at leader 2's last)
    let mut eng = eng();

    let mut lh = eng.log_handler();
    lh.state.purge_upto = Some(log_id(2, 1, 4));
    lh.purge_log();

    assert_eq!(Some(&log_id(2, 1, 4)), lh.state.last_purged_log_id());
    assert_eq!(Some(&log_id(2, 1, 4)), lh.state.log_ids.purged());
    // leader 2 is completely purged, only leader 4 remains
    assert_eq!(vec![log_id(4, 1, 6)], lh.state.log_ids.key_log_ids());
    assert_eq!(Some(&log_id(4, 1, 6)), lh.state.last_log_id());

    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(2, 1, 4),
            can_postpone: true,
        }],
        lh.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_purge_log_go_pass_last_key_log() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // Purge to 5 (within leader 4's range)
    let mut eng = eng();

    let mut lh = eng.log_handler();
    lh.state.purge_upto = Some(log_id(4, 1, 5));
    lh.purge_log();

    assert_eq!(Some(&log_id(4, 1, 5)), lh.state.last_purged_log_id());
    assert_eq!(Some(&log_id(4, 1, 5)), lh.state.log_ids.purged());
    // Only leader 4's log at 6 remains
    assert_eq!(vec![log_id(4, 1, 6)], lh.state.log_ids.key_log_ids());
    assert_eq!(Some(&log_id(4, 1, 6)), lh.state.last_log_id());

    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(4, 1, 5),
            can_postpone: true,
        }],
        lh.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_purge_log_to_last_log_id() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // Purge to 6 (at last log): the purge stays inside the stored log
    let mut eng = eng();

    let mut lh = eng.log_handler();
    lh.state.purge_upto = Some(log_id(4, 1, 6));
    lh.purge_log();

    assert_eq!(Some(&log_id(4, 1, 6)), lh.state.last_purged_log_id());
    assert_eq!(Some(&log_id(4, 1, 6)), lh.state.log_ids.purged());
    // All logs purged, key_log_ids is empty
    assert!(lh.state.log_ids.key_log_ids().is_empty());
    // last_log_id returns the purged log when all logs are purged
    assert_eq!(Some(&log_id(4, 1, 6)), lh.state.last_log_id());

    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(4, 1, 6),
            can_postpone: true,
        }],
        lh.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_purge_log_go_pass_last_log_id() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // Purge to 7 (beyond last log): the log writes behind the purge must wait for it
    let mut eng = eng();

    let mut lh = eng.log_handler();
    lh.state.purge_upto = Some(log_id(4, 1, 7));
    lh.purge_log();

    assert_eq!(Some(&log_id(4, 1, 7)), lh.state.last_purged_log_id());
    assert_eq!(Some(&log_id(4, 1, 7)), lh.state.log_ids.purged());
    // All logs purged, key_log_ids is empty
    assert!(lh.state.log_ids.key_log_ids().is_empty());
    // last_log_id returns the purged log when all logs are purged
    assert_eq!(Some(&log_id(4, 1, 7)), lh.state.last_log_id());

    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(4, 1, 7),
            can_postpone: false,
        }],
        lh.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_purge_log_to_higher_leader_lgo() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // Purge to 7 with higher leader (installing snapshot scenario)
    let mut eng = eng();

    let mut lh = eng.log_handler();
    lh.state.purge_upto = Some(log_id(5, 1, 7));
    lh.purge_log();

    assert_eq!(Some(&log_id(5, 1, 7)), lh.state.last_purged_log_id());
    assert_eq!(Some(&log_id(5, 1, 7)), lh.state.log_ids.purged());
    // All logs purged, key_log_ids is empty
    assert!(lh.state.log_ids.key_log_ids().is_empty());
    // last_log_id returns the purged log when all logs are purged
    assert_eq!(Some(&log_id(5, 1, 7)), lh.state.last_log_id());

    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(5, 1, 7),
            can_postpone: false,
        }],
        lh.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_schedule_policy_based_purge_nothing_eligible() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // The snapshot ends at 4 and keeps 2 logs, so the policy ends at 3, the first unpurged index.
    let mut eng = eng();
    eng.config.purge_batch_size = 0;
    eng.config.max_in_snapshot_log_to_keep = 2;
    let last_log = crate::storage::AtLogPosition::new(log_id(2, 1, 4), ());
    eng.state.snapshot_meta = crate::storage::SnapshotMeta::new(Some(last_log), None);
    let before = (*eng.state).clone();

    let mut lh = eng.log_handler();
    lh.schedule_policy_based_purge();

    assert_eq!(before, *lh.state);
    assert_eq!(0, lh.output.take_commands().len());

    Ok(())
}

#[test]
fn test_schedule_policy_based_purge_keeps_a_higher_boundary() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // A manual purge waits to purge up to 6; the policy allows up to 5.
    let mut eng = eng();
    eng.config.purge_batch_size = 0;
    eng.config.max_in_snapshot_log_to_keep = 0;
    let last_log = crate::storage::AtLogPosition::new(log_id(4, 1, 5), ());
    eng.state.snapshot_meta = crate::storage::SnapshotMeta::new(Some(last_log), None);
    eng.state.purge_upto = Some(log_id(4, 1, 6));
    let before = (*eng.state).clone();

    let mut lh = eng.log_handler();
    assert_eq!(Some(log_id(4, 1, 5)), lh.calc_purge_upto());
    lh.schedule_policy_based_purge();

    assert_eq!(before, *lh.state);
    assert_eq!(0, lh.output.take_commands().len());

    Ok(())
}

#[test]
fn test_schedule_policy_based_purge() -> anyhow::Result<()> {
    // Setup: purged at 2, leader 2 at 3-4, leader 4 at 5-6
    // The snapshot ends at 5 and keeps 1 log, so logs 3 and 4 make a full batch of 2.
    let mut eng = eng();
    eng.config.purge_batch_size = 2;
    eng.config.max_in_snapshot_log_to_keep = 1;
    let last_log = crate::storage::AtLogPosition::new(log_id(4, 1, 5), ());
    eng.state.snapshot_meta = crate::storage::SnapshotMeta::new(Some(last_log), None);

    let mut lh = eng.log_handler();
    lh.schedule_policy_based_purge();

    assert_eq!(Some(&log_id(2, 1, 4)), lh.state.purge_upto());
    assert_eq!(0, lh.output.take_commands().len());

    lh.purge_log();

    assert_eq!(
        vec![Command::PurgeLog {
            upto: log_id(2, 1, 4),
            can_postpone: true,
        }],
        lh.output.take_commands()
    );

    Ok(())
}
