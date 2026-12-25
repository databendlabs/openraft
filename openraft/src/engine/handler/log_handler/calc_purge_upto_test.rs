use crate::LogId;
use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::storage::AtLogPosition;
use crate::storage::SnapshotMeta;
use crate::type_config::alias::LeaderIdOf;
use crate::type_config::alias::LogIdOf;
use crate::vote::RaftLeaderIdExt;

fn log_id(term: u64, index: u64) -> LogIdOf<UTConfig> {
    LogId {
        leader_id: LeaderIdOf::<UTConfig>::new_committed(term, 0),
        index,
    }
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    // Last-per-leader format:
    // - leader 0: index 0
    // - leader 1: indices 1-2
    // - leader 3: indices 3-4
    // - leader 5: index 5
    eng.state.log_ids = LogIdList::new(None, vec![log_id(0, 0), log_id(1, 2), log_id(3, 4), log_id(5, 5)]);
    eng
}

#[test]
fn test_calc_purge_upto() {
    // last_purged_log_id, last_snapshot_log_id, max_keep, want
    // last_applied should not affect the purge
    let cases = vec![
        //
        (None, None, 0, None),
        (None, None, 1, None),
        //
        (None, Some(log_id(1, 1)), 0, Some(log_id(1, 1))),
        (None, Some(log_id(1, 1)), 1, Some(log_id(0, 0))),
        (None, Some(log_id(1, 1)), 2, None),
        //
        (Some(log_id(0, 0)), Some(log_id(1, 1)), 0, Some(log_id(1, 1))),
        (Some(log_id(0, 0)), Some(log_id(1, 1)), 1, None),
        (Some(log_id(0, 0)), Some(log_id(1, 1)), 2, None),
        //
        (None, Some(log_id(3, 4)), 0, Some(log_id(3, 4))),
        (None, Some(log_id(3, 4)), 1, Some(log_id(3, 3))),
        (None, Some(log_id(3, 4)), 2, Some(log_id(1, 2))),
        (None, Some(log_id(3, 4)), 3, Some(log_id(1, 1))),
        (None, Some(log_id(3, 4)), 4, Some(log_id(0, 0))),
        (None, Some(log_id(3, 4)), 5, None),
        //
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 0, Some(log_id(3, 4))),
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 1, Some(log_id(3, 3))),
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 2, None),
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 3, None),
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 4, None),
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 5, None),
    ];

    for (last_purged, snapshot_last_log_id, max_keep, want) in cases {
        let mut eng = eng();
        eng.config.max_in_snapshot_log_to_keep = max_keep;
        eng.config.purge_batch_size = 1;

        if let Some(last_purged) = last_purged {
            eng.state.log_ids.purge(&last_purged);
        }
        let last_log = snapshot_last_log_id.map(|log_id| AtLogPosition::new(log_id, ()));
        eng.state.snapshot_meta = SnapshotMeta::new(last_log, None);
        let got = eng.log_handler().calc_purge_upto();

        assert_eq!(
            want, got,
            "case: last_purged: {:?}, snapshot_last_log_id: {:?}, max_keep: {}",
            last_purged, snapshot_last_log_id, max_keep
        );
    }
}

/// A purge needs at least one eligible log and a full batch, also with a batch size of 0 or one too
/// large to add to an index.
#[test]
fn test_calc_purge_upto_batch_size() {
    // last_purged_log_id, last_snapshot_log_id, max_keep, batch_size, want
    let cases = vec![
        // No snapshot.
        (None, None, 0, 0, None),
        (None, None, 0, 1, None),
        // The kept logs cover the whole snapshot.
        (None, Some(log_id(1, 1)), 2, 0, None),
        (None, Some(log_id(1, 1)), 3, 0, None),
        // The policy end is at or behind the first unpurged index, 3.
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 2, 0, None),
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 3, 0, None),
        // 5 logs are eligible: a batch of up to 5 purges them.
        (None, Some(log_id(3, 4)), 0, 0, Some(log_id(3, 4))),
        (None, Some(log_id(3, 4)), 0, 4, Some(log_id(3, 4))),
        (None, Some(log_id(3, 4)), 0, 5, Some(log_id(3, 4))),
        (None, Some(log_id(3, 4)), 0, 6, None),
        (None, Some(log_id(3, 4)), 0, u64::MAX, None),
        // After a purge up to 2, 2 logs are eligible.
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 0, 2, Some(log_id(3, 4))),
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 0, 3, None),
        (Some(log_id(1, 2)), Some(log_id(3, 4)), 0, u64::MAX, None),
    ];

    for (last_purged, snapshot_last_log_id, max_keep, batch_size, want) in cases {
        let mut eng = eng();
        eng.config.max_in_snapshot_log_to_keep = max_keep;
        eng.config.purge_batch_size = batch_size;

        if let Some(last_purged) = last_purged {
            eng.state.log_ids.purge(&last_purged);
        }
        let last_log = snapshot_last_log_id.map(|log_id| AtLogPosition::new(log_id, ()));
        eng.state.snapshot_meta = SnapshotMeta::new(last_log, None);
        let got = eng.log_handler().calc_purge_upto();

        assert_eq!(
            want, got,
            "case: last_purged: {:?}, snapshot_last_log_id: {:?}, max_keep: {}, batch_size: {}",
            last_purged, snapshot_last_log_id, max_keep, batch_size
        );
    }
}
