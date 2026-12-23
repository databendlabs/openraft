use std::cell::Cell;
use std::collections::HashMap;

use crate::LogId;
use crate::RaftLogReader;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::UtClid;
use crate::engine::testing::log_id;
use crate::entry::RaftEntry;
use crate::log_id::raft_log_id_ext::RaftLogIdExt;
use crate::storage::RaftLogReaderExt;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;

/// Mock RaftLogReader for testing get_key_log_ids; `log_id_list_prop_test` uses it too.
///
/// It serves only the single-index reads `index..=index` that `get_log_id` makes, and panics on any
/// other range. So it never computes an exclusive end, which `u64::MAX` does not have.
pub(super) struct MockLogReader {
    logs: HashMap<u64, LogIdOf<UTConfig>>,

    /// Every index a read asked for, in order.
    pub(super) reads: Vec<u64>,
}

impl MockLogReader {
    pub(super) fn new(logs: Vec<LogIdOf<UTConfig>>) -> Self {
        let mut map = HashMap::new();
        for log_id in logs {
            map.insert(log_id.index(), log_id);
        }
        Self {
            logs: map,
            reads: Vec::new(),
        }
    }
}

impl RaftLogReader<UTConfig> for MockLogReader {
    async fn try_get_log_entries<RNG>(
        &mut self,
        range: RNG,
    ) -> Result<Vec<<UTConfig as crate::RaftTypeConfig>::Entry>, std::io::Error>
    where
        RNG: std::ops::RangeBounds<u64> + Clone + std::fmt::Debug + crate::OptionalSend,
    {
        use std::ops::Bound;

        let index = match (range.start_bound(), range.end_bound()) {
            (Bound::Included(&first), Bound::Included(&last)) if first == last => first,
            _ => panic!("MockLogReader serves only single-index reads `i..=i`, got {range:?}"),
        };

        self.reads.push(index);

        // A missing entry yields no entry, which `get_log_id` reports as a `StorageError`.
        let entry = self.logs.get(&index).map(|log_id| EntryOf::<UTConfig>::new_blank(*log_id));
        Ok(entry.into_iter().collect())
    }

    async fn read_vote(&mut self) -> Result<Option<<UTConfig as crate::RaftTypeConfig>::Vote>, std::io::Error> {
        Ok(None)
    }
}

#[test]
fn test_log_id_list_extend_from_same_leader() -> anyhow::Result<()> {
    let mut ids = LogIdList::<UtClid>::default();

    // Extend one log id to an empty LogIdList: Just store it directly

    ids.extend_from_same_leader([log_id(1, 1, 2)]);
    assert_eq!(vec![log_id(1, 1, 2)], ids.key_log_ids());

    // Extend two log ids that are adjacent to the last stored one.
    // Same leader: only keep the last log id.

    ids.extend_from_same_leader([
        log_id(1, 1, 3), //
        log_id(1, 1, 4),
    ]);
    assert_eq!(
        vec![log_id(1, 1, 4)],
        ids.key_log_ids(),
        "same leader as the last, replace with last"
    );

    // Extend 3 log id with new leader id.
    // Different leader: push new entry (last log of new leader).

    ids.extend_from_same_leader([
        log_id(2, 1, 5), //
        log_id(2, 1, 6),
        log_id(2, 1, 7),
    ]);
    assert_eq!(
        vec![
            log_id(1, 1, 4), //
            log_id(2, 1, 7)
        ],
        ids.key_log_ids(),
        "different leader as the last"
    );

    Ok(())
}

#[test]
fn test_log_id_list_extend() -> anyhow::Result<()> {
    let mut ids = LogIdList::<UtClid>::default();

    // Extend one log id to an empty LogIdList: Just store it directly

    ids.extend([log_id(1, 1, 2)]);
    assert_eq!(vec![log_id(1, 1, 2)], ids.key_log_ids());

    // Extend two log ids that are adjacent to the last stored one.
    // Same leader: replace with the last.

    ids.extend([
        log_id(1, 1, 3), //
        log_id(1, 1, 4),
    ]);
    assert_eq!(vec![log_id(1, 1, 4)], ids.key_log_ids(), "same leader as the last");

    // Extend 3 log id with different leader id.
    // First one (1,1,5) same leader -> replace: [log_id(1,1,5)]
    // Second (2,1,6) different leader -> push: [log_id(1,1,5), log_id(2,1,6)]
    // Third (2,1,7) same leader -> replace: [log_id(1,1,5), log_id(2,1,7)]

    ids.extend([
        log_id(1, 1, 5), //
        log_id(2, 1, 6),
        log_id(2, 1, 7),
    ]);
    assert_eq!(
        vec![
            log_id(1, 1, 5), //
            log_id(2, 1, 7)
        ],
        ids.key_log_ids(),
        "last 2 have the same leaders"
    );

    // Extend 3 log id with different leader id.
    // (2,1,8) same leader -> replace: [log_id(1,1,5), log_id(2,1,8)]
    // (2,1,9) same leader -> replace: [log_id(1,1,5), log_id(2,1,9)]
    // (3,1,10) different leader -> push: [log_id(1,1,5), log_id(2,1,9), log_id(3,1,10)]

    ids.extend([
        log_id(2, 1, 8), //
        log_id(2, 1, 9),
        log_id(3, 1, 10),
    ]);
    assert_eq!(
        vec![
            log_id(1, 1, 5), //
            log_id(2, 1, 9),
            log_id(3, 1, 10),
        ],
        ids.key_log_ids(),
        "last 2 have different leaders"
    );

    Ok(())
}

#[test]
fn test_log_id_list_append() -> anyhow::Result<()> {
    let mut ids = LogIdList::<UtClid>::default();

    // Append log id one by one, check the internally constructed `key_log_id` as expected.
    // With last-per-leader: same leader replaces, different leader pushes.

    let cases = vec![
        (log_id(1, 1, 2), vec![log_id(1, 1, 2)]),
        (log_id(1, 1, 3), vec![log_id(1, 1, 3)]), // same leader, replace
        (log_id(1, 1, 4), vec![log_id(1, 1, 4)]), // same leader, replace
        (log_id(2, 1, 5), vec![log_id(1, 1, 4), log_id(2, 1, 5)]), // different leader, push
        (log_id(2, 1, 7), vec![log_id(1, 1, 4), log_id(2, 1, 7)]), // same leader, replace
        (log_id(2, 1, 9), vec![log_id(1, 1, 4), log_id(2, 1, 9)]), // same leader, replace
    ];

    for (new_log_id, want) in cases {
        ids.append(new_log_id);
        assert_eq!(want, ids.key_log_ids());
    }

    Ok(())
}

#[test]
fn test_log_id_list_truncate() -> anyhow::Result<()> {
    // Sample data for test (last-per-leader format)
    // With purged=None, first log is at index 0
    // Represents logs:
    // - Leader 2: indices 0-2
    // - Leader 3: indices 3-5
    // - Leader 6: indices 6-8
    // - Leader 9: indices 9-11
    let make_ids = || {
        LogIdList::<UtClid>::new(None, vec![
            log_id(2, 1, 2),  // last of leader 2
            log_id(3, 1, 5),  // last of leader 3
            log_id(6, 1, 8),  // last of leader 6
            log_id(9, 1, 11), // last of leader 9
        ])
    };

    // truncate(at) removes logs from index `at` onwards, keeps 0..(at-1)
    let cases = vec![
        (0, vec![]),                                                  // keep nothing
        (1, vec![log_id(2, 1, 0)]),                                   // keep 0
        (2, vec![log_id(2, 1, 1)]),                                   // keep 0-1
        (3, vec![log_id(2, 1, 2)]),                                   // keep 0-2
        (4, vec![log_id(2, 1, 2), log_id(3, 1, 3)]),                  // keep 0-3
        (5, vec![log_id(2, 1, 2), log_id(3, 1, 4)]),                  // keep 0-4
        (6, vec![log_id(2, 1, 2), log_id(3, 1, 5)]),                  // keep 0-5
        (7, vec![log_id(2, 1, 2), log_id(3, 1, 5), log_id(6, 1, 6)]), // keep 0-6
        (8, vec![log_id(2, 1, 2), log_id(3, 1, 5), log_id(6, 1, 7)]), // keep 0-7
        (9, vec![log_id(2, 1, 2), log_id(3, 1, 5), log_id(6, 1, 8)]), // keep 0-8
        (10, vec![
            log_id(2, 1, 2),
            log_id(3, 1, 5),
            log_id(6, 1, 8),
            log_id(9, 1, 9),
        ]), // keep 0-9
        (11, vec![
            log_id(2, 1, 2),
            log_id(3, 1, 5),
            log_id(6, 1, 8),
            log_id(9, 1, 10),
        ]), // keep 0-10
        (12, vec![
            log_id(2, 1, 2),
            log_id(3, 1, 5),
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]), // keep all
        (13, vec![
            log_id(2, 1, 2),
            log_id(3, 1, 5),
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]), // keep all
    ];

    for (at, want) in cases {
        let mut ids = make_ids();

        ids.truncate(at);
        assert_eq!(want, ids.key_log_ids(), "truncate since: [{}, +oo)", at);
    }

    Ok(())
}

#[test]
fn test_log_id_list_purge() -> anyhow::Result<()> {
    // Purge on an empty log id list:
    {
        let mut ids = LogIdList::<UtClid>::new(None, vec![]);
        ids.purge(&log_id(2, 1, 2));
        assert_eq!(Some(&log_id(2, 1, 2)), ids.purged());
        assert!(ids.key_log_ids().is_empty());
    }

    // Sample data for test (last-per-leader format)
    // Represents logs:
    // - Leader 2: index 2
    // - Leader 3: indices 3-5
    // - Leader 6: indices 6-8
    // - Leader 9: indices 9-11
    let make_ids = || {
        LogIdList::<UtClid>::new(None, vec![
            log_id(2, 1, 2),  // last of leader 2
            log_id(3, 1, 5),  // last of leader 3
            log_id(6, 1, 8),  // last of leader 6
            log_id(9, 1, 11), // last of leader 9
        ])
    };

    // Test cases: (purge_upto, expected_purged, expected_key_log_ids)
    let cases: Vec<(_, Option<_>, Vec<_>)> = vec![
        // Purge before first log - still sets purged field
        (log_id(2, 1, 1), Some(log_id(2, 1, 1)), vec![
            log_id(2, 1, 2),
            log_id(3, 1, 5),
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]),
        // Purge exactly at first entry (index 2, leader 2's last)
        (log_id(2, 1, 2), Some(log_id(2, 1, 2)), vec![
            log_id(3, 1, 5),
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]),
        // Purge within leader 3's range
        (log_id(3, 1, 3), Some(log_id(3, 1, 3)), vec![
            log_id(3, 1, 5),
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]),
        (log_id(3, 1, 4), Some(log_id(3, 1, 4)), vec![
            log_id(3, 1, 5),
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]),
        // Purge at leader 3's last index
        (log_id(3, 1, 5), Some(log_id(3, 1, 5)), vec![
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]),
        // Purge within leader 6's range
        (log_id(6, 1, 6), Some(log_id(6, 1, 6)), vec![
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]),
        (log_id(6, 1, 7), Some(log_id(6, 1, 7)), vec![
            log_id(6, 1, 8),
            log_id(9, 1, 11),
        ]),
        // Purge at leader 6's last index
        (log_id(6, 1, 8), Some(log_id(6, 1, 8)), vec![log_id(9, 1, 11)]),
        // Purge within leader 9's range
        (log_id(9, 1, 9), Some(log_id(9, 1, 9)), vec![log_id(9, 1, 11)]),
        (log_id(9, 1, 10), Some(log_id(9, 1, 10)), vec![log_id(9, 1, 11)]),
        // Purge at/beyond last log
        (log_id(9, 1, 11), Some(log_id(9, 1, 11)), vec![]),
        (log_id(9, 1, 12), Some(log_id(9, 1, 12)), vec![]),
        (log_id(10, 1, 12), Some(log_id(10, 1, 12)), vec![]),
    ];

    for (upto, want_purged, want_key_log_ids) in cases {
        let mut ids = make_ids();

        ids.purge(&upto);
        assert_eq!(
            want_purged.as_ref(),
            ids.purged(),
            "purge upto: {} - purged field",
            upto
        );
        assert_eq!(
            want_key_log_ids,
            ids.key_log_ids(),
            "purge upto: {} - key_log_ids",
            upto
        );
    }

    Ok(())
}

#[test]
fn test_log_id_list_get_log_id() -> anyhow::Result<()> {
    // Get log id from empty list always returns `None`.

    let ids = LogIdList::<UtClid>::default();

    assert!(ids.get(0).is_none());
    assert!(ids.get(1).is_none());
    assert!(ids.get(2).is_none());

    // Get log id that is a key log id or not.
    // Last-per-leader format:
    // - Leader 1: indices 0-2 (last at 2)
    // - Leader 3: indices 3-5 (last at 5)
    // - Leader 5: indices 6-7 (last at 7)
    // - Leader 7: indices 8-10 (last at 10)

    let ids = LogIdList::<UtClid>::new(None, vec![
        log_id(1, 1, 2),  // last of leader 1
        log_id(3, 1, 5),  // last of leader 3
        log_id(5, 1, 7),  // last of leader 5
        log_id(7, 1, 10), // last of leader 7
    ]);

    assert_eq!(Some(log_id(1, 1, 0)), ids.get(0));
    assert_eq!(Some(log_id(1, 1, 1)), ids.get(1));
    assert_eq!(Some(log_id(1, 1, 2)), ids.get(2));
    assert_eq!(Some(log_id(3, 1, 3)), ids.get(3));
    assert_eq!(Some(log_id(3, 1, 4)), ids.get(4));
    assert_eq!(Some(log_id(3, 1, 5)), ids.get(5));
    assert_eq!(Some(log_id(5, 1, 6)), ids.get(6));
    assert_eq!(Some(log_id(5, 1, 7)), ids.get(7));
    assert_eq!(Some(log_id(7, 1, 8)), ids.get(8));
    assert_eq!(Some(log_id(7, 1, 9)), ids.get(9));
    assert_eq!(Some(log_id(7, 1, 10)), ids.get(10));
    assert_eq!(None, ids.get(11));

    Ok(())
}

#[test]
fn test_log_id_list_last() -> anyhow::Result<()> {
    // Test last() which returns key_log_ids.last().or(purged.as_ref())

    // 0 elements, no purged
    let ids = LogIdList::<UtClid>::default();
    assert_eq!(None, ids.last());

    // 0 elements, with purged
    let ids = LogIdList::<UtClid>::new(Some(log_id(2, 1, 5)), vec![]);
    assert_eq!(Some(&log_id(2, 1, 5)), ids.last());

    // 1 element, no purged
    let ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3)]);
    assert_eq!(Some(&log_id(1, 1, 3)), ids.last());

    // 1 element, with purged
    let ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![log_id(1, 1, 5)]);
    assert_eq!(Some(&log_id(1, 1, 5)), ids.last());
    assert_eq!(Some(log_id(1, 1, 5).to_ref()), ids.last_ref());
    assert_eq!(
        Some(log_id(1, 1, 5).committed_leader_id()),
        ids.last_committed_leader_id()
    );

    // 2 elements, no purged
    let ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3), log_id(2, 1, 6)]);
    assert_eq!(Some(&log_id(2, 1, 6)), ids.last());

    // 2 elements, with purged
    let ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![log_id(1, 1, 5), log_id(2, 1, 8)]);
    assert_eq!(Some(&log_id(2, 1, 8)), ids.last());

    Ok(())
}

#[test]
fn test_log_id_list_first() -> anyhow::Result<()> {
    // Test first() which returns first log id
    // Leader comes from key_log_ids[0], index is purged.index + 1 (or 0)

    // 0 elements, no purged
    let ids = LogIdList::<UtClid>::default();
    assert_eq!(None, ids.first());

    // 0 elements, with purged - returns None (no key_log_ids)
    let ids = LogIdList::<UtClid>::new(Some(log_id(2, 1, 5)), vec![]);
    assert_eq!(None, ids.first());

    // 1 element, no purged - first index is 0
    let ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3)]);
    assert_eq!(Some(log_id(1, 1, 0).to_ref()), ids.first());

    // 1 element, with purged - first index is purged.index + 1 = 3
    let ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![log_id(1, 1, 5)]);
    assert_eq!(Some(log_id(1, 1, 3).to_ref()), ids.first());

    // 2 elements, no purged - first index is 0
    let ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3), log_id(2, 1, 6)]);
    assert_eq!(Some(log_id(1, 1, 0).to_ref()), ids.first());

    // 2 elements, with purged - first index is purged.index + 1 = 3
    let ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![log_id(1, 1, 5), log_id(2, 1, 8)]);
    assert_eq!(Some(log_id(1, 1, 3).to_ref()), ids.first());

    Ok(())
}

#[test]
fn test_log_id_list_ref_at_with_purged() -> anyhow::Result<()> {
    // Test ref_at() accessing various indices when purged is set
    // Setup: purged at 5 (leader 2), key_log_ids = [log_id(2,1,8)]
    // This means: leader 2's logs span indices 6-8

    let ids = LogIdList::<UtClid>::new(Some(log_id(2, 1, 5)), vec![log_id(2, 1, 8)]);

    // Access before purged - None
    assert_eq!(None, ids.ref_at(4));

    // Access at purged index - returns purged
    assert_eq!(Some(log_id(2, 1, 5).to_ref()), ids.ref_at(5));

    // Access after purged, in range (6, 7)
    assert_eq!(Some(log_id(2, 1, 6).to_ref()), ids.ref_at(6));
    assert_eq!(Some(log_id(2, 1, 7).to_ref()), ids.ref_at(7));

    // Access at last
    assert_eq!(Some(log_id(2, 1, 8).to_ref()), ids.ref_at(8));

    // Access beyond last - None
    assert_eq!(None, ids.ref_at(9));

    // All purged, access purged index
    let ids = LogIdList::<UtClid>::new(Some(log_id(2, 1, 5)), vec![]);
    assert_eq!(Some(log_id(2, 1, 5).to_ref()), ids.ref_at(5));

    // All purged, access other indices - None
    assert_eq!(None, ids.ref_at(4));
    assert_eq!(None, ids.ref_at(6));

    Ok(())
}

#[test]
fn test_log_id_list_get_with_purged() -> anyhow::Result<()> {
    // Test get() with purged set
    // Setup: purged at 2 (leader 1), key_log_ids = [log_id(1,1,5), log_id(3,1,8)]
    // Logs: leader 1 at 3-5, leader 3 at 6-8

    let ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![log_id(1, 1, 5), log_id(3, 1, 8)]);

    // Before purged - None
    assert_eq!(None, ids.get(0));
    assert_eq!(None, ids.get(1));

    // At purged index
    assert_eq!(Some(log_id(1, 1, 2)), ids.get(2));

    // Within leader 1's range (3-5)
    assert_eq!(Some(log_id(1, 1, 3)), ids.get(3));
    assert_eq!(Some(log_id(1, 1, 4)), ids.get(4));
    assert_eq!(Some(log_id(1, 1, 5)), ids.get(5));

    // Within leader 3's range (6-8)
    assert_eq!(Some(log_id(3, 1, 6)), ids.get(6));
    assert_eq!(Some(log_id(3, 1, 7)), ids.get(7));
    assert_eq!(Some(log_id(3, 1, 8)), ids.get(8));

    // Beyond last - None
    assert_eq!(None, ids.get(9));

    Ok(())
}

#[test]
fn test_log_id_list_get_at_or_before() -> anyhow::Result<()> {
    let leader = |term, node_id| *log_id(term, node_id, 0).committed_leader_id();

    tracing::info!("purged at 2; leader 1 at 3-5, leader 3 at 6-8, leader 5 at 9");
    {
        let ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![
            log_id(1, 1, 5),
            log_id(3, 1, 8),
            log_id(5, 1, 9),
        ]);

        // An index inside the leader's run is returned as is.
        assert_eq!(Some(log_id(1, 1, 4)), ids.get_at_or_before(&leader(1, 1), 4));

        // A later index is clipped to the last log of the run.
        assert_eq!(Some(log_id(1, 1, 5)), ids.get_at_or_before(&leader(1, 1), 7));
        assert_eq!(Some(log_id(3, 1, 8)), ids.get_at_or_before(&leader(3, 1), 100));

        // The purge boundary is still known; earlier purged positions are not.
        assert_eq!(Some(log_id(1, 1, 2)), ids.get_at_or_before(&leader(1, 1), 2));
        assert_eq!(None, ids.get_at_or_before(&leader(1, 1), 1));

        // An index before the leader's run belongs to an earlier leader.
        assert_eq!(None, ids.get_at_or_before(&leader(3, 1), 5));

        // A leader without logs, including one that differs only by node id, has no position.
        assert_eq!(None, ids.get_at_or_before(&leader(2, 1), 7));
        assert_eq!(None, ids.get_at_or_before(&leader(3, 2), 7));
        assert_eq!(None, ids.get_at_or_before(&leader(6, 1), 100));
    }

    tracing::info!("purged at 5 by leader 2, whose other logs are all purged; leader 4 at 6-9");
    {
        let ids = LogIdList::<UtClid>::new(Some(log_id(2, 1, 5)), vec![log_id(4, 1, 9)]);

        assert_eq!(Some(log_id(2, 1, 5)), ids.get_at_or_before(&leader(2, 1), 7));
        assert_eq!(Some(log_id(2, 1, 5)), ids.get_at_or_before(&leader(2, 1), 5));
        assert_eq!(None, ids.get_at_or_before(&leader(2, 1), 4));
        assert_eq!(Some(log_id(4, 1, 6)), ids.get_at_or_before(&leader(4, 1), 6));
    }

    tracing::info!("all logs purged at 5");
    {
        let ids = LogIdList::<UtClid>::new(Some(log_id(2, 1, 5)), vec![]);

        assert_eq!(Some(log_id(2, 1, 5)), ids.get_at_or_before(&leader(2, 1), 9));
        assert_eq!(None, ids.get_at_or_before(&leader(2, 1), 4));
        assert_eq!(None, ids.get_at_or_before(&leader(1, 1), 9));
    }

    tracing::info!("empty list");
    {
        let ids = LogIdList::<UtClid>::default();

        assert_eq!(None, ids.get_at_or_before(&leader(1, 1), 0));
    }

    Ok(())
}

#[test]
fn test_log_id_list_truncate_with_purged() -> anyhow::Result<()> {
    // Test truncate() when purged is set
    // Setup: purged at 2 (leader 1), key_log_ids = [log_id(1,1,5), log_id(2,1,8)]
    // Logs: purged at 2, leader 1: 3-5, leader 2: 6-8

    let make_ids = || LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![log_id(1, 1, 5), log_id(2, 1, 8)]);

    // truncate(3) - keep nothing in key_log_ids (truncate from first available index)
    {
        let mut ids = make_ids();
        ids.truncate(3);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert!(ids.key_log_ids().is_empty());
    }

    // truncate(4) - keep index 3
    {
        let mut ids = make_ids();
        ids.truncate(4);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 3)], ids.key_log_ids());
    }

    // truncate(5) - keep indices 3-4
    {
        let mut ids = make_ids();
        ids.truncate(5);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 4)], ids.key_log_ids());
    }

    // truncate(6) - keep indices 3-5 (all of leader 1)
    {
        let mut ids = make_ids();
        ids.truncate(6);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 5)], ids.key_log_ids());
    }

    // truncate(7) - keep indices 3-6
    {
        let mut ids = make_ids();
        ids.truncate(7);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 5), log_id(2, 1, 6)], ids.key_log_ids());
    }

    // truncate(8) - keep indices 3-7
    {
        let mut ids = make_ids();
        ids.truncate(8);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 5), log_id(2, 1, 7)], ids.key_log_ids());
    }

    // truncate(9) - keep all (indices 3-8)
    {
        let mut ids = make_ids();
        ids.truncate(9);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 5), log_id(2, 1, 8)], ids.key_log_ids());
    }

    Ok(())
}

#[test]
fn test_log_id_list_append_with_purged() -> anyhow::Result<()> {
    // Test append() when starting with purged set and empty key_log_ids
    // Setup: purged at 2 (leader 1), key_log_ids = []

    let mut ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![]);

    // Append same leader as purged - should push (not compare with purged)
    ids.append(log_id(1, 1, 3));
    assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
    assert_eq!(vec![log_id(1, 1, 3)], ids.key_log_ids());

    // Append same leader again - replaces
    ids.append(log_id(1, 1, 4));
    assert_eq!(vec![log_id(1, 1, 4)], ids.key_log_ids());

    // Append different leader - pushes
    ids.append(log_id(2, 1, 5));
    assert_eq!(vec![log_id(1, 1, 4), log_id(2, 1, 5)], ids.key_log_ids());

    Ok(())
}

#[test]
fn test_log_id_list_append_with_purged_different_leader() -> anyhow::Result<()> {
    // Test append() when purged is Some, key_log_ids is empty, and new log has different leader
    // Setup: purged at 2 (leader 1), key_log_ids = []

    let mut ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![]);

    // Append different leader than purged - should push
    ids.append(log_id(2, 1, 3));
    assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
    assert_eq!(vec![log_id(2, 1, 3)], ids.key_log_ids());

    Ok(())
}

#[test]
fn test_log_id_list_extend_with_purged() -> anyhow::Result<()> {
    // Test extend() when purged is Some and key_log_ids is empty

    // Case 1: Extend with same leader as purged
    {
        let mut ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![]);
        ids.extend([log_id(1, 1, 3), log_id(1, 1, 4)]);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 4)], ids.key_log_ids());
    }

    // Case 2: Extend with different leader than purged
    {
        let mut ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![]);
        ids.extend([log_id(2, 1, 3), log_id(2, 1, 4)]);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(2, 1, 4)], ids.key_log_ids());
    }

    // Case 3: Extend with mixed leaders, starting with same as purged
    {
        let mut ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![]);
        ids.extend([log_id(1, 1, 3), log_id(2, 1, 4), log_id(2, 1, 5)]);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 3), log_id(2, 1, 5)], ids.key_log_ids());
    }

    Ok(())
}

#[test]
fn test_log_id_list_extend_from_same_leader_with_purged() -> anyhow::Result<()> {
    // Test extend_from_same_leader() when purged is Some and key_log_ids is empty

    // Case 1: Extend with same leader as purged
    {
        let mut ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![]);
        ids.extend_from_same_leader([log_id(1, 1, 3), log_id(1, 1, 4), log_id(1, 1, 5)]);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 5)], ids.key_log_ids());
    }

    // Case 2: Extend with different leader than purged
    {
        let mut ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![]);
        ids.extend_from_same_leader([log_id(2, 1, 3), log_id(2, 1, 4), log_id(2, 1, 5)]);
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(2, 1, 5)], ids.key_log_ids());
    }

    Ok(())
}

#[test]
fn test_log_id_list_purge_edge_cases() -> anyhow::Result<()> {
    // Additional purge edge cases with 0, 1, 2 elements

    // 0 elements: Purge on empty with prior purge (should update purged)
    {
        let mut ids = LogIdList::<UtClid>::new(Some(log_id(1, 1, 2)), vec![]);
        ids.purge(&log_id(2, 1, 5));
        assert_eq!(Some(&log_id(2, 1, 5)), ids.purged());
        assert!(ids.key_log_ids().is_empty());
    }

    // 1 element: Purge before the single entry's range
    // Setup: purged=None, key_log_ids=[log_id(1,1,3)] means logs at 0-3
    {
        let mut ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3)]);
        ids.purge(&log_id(1, 1, 1));
        assert_eq!(Some(&log_id(1, 1, 1)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 3)], ids.key_log_ids());
    }

    // 1 element: Purge at the single entry's last index
    {
        let mut ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3)]);
        ids.purge(&log_id(1, 1, 3));
        assert_eq!(Some(&log_id(1, 1, 3)), ids.purged());
        assert!(ids.key_log_ids().is_empty());
    }

    // 1 element: Purge beyond the single entry
    {
        let mut ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3)]);
        ids.purge(&log_id(1, 1, 5));
        assert_eq!(Some(&log_id(1, 1, 5)), ids.purged());
        assert!(ids.key_log_ids().is_empty());
    }

    // 2 elements: Purge within first leader's range
    // [log_id(1,1,3), log_id(2,1,6)] means leader 1: 0-3, leader 2: 4-6
    {
        let mut ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3), log_id(2, 1, 6)]);
        ids.purge(&log_id(1, 1, 2));
        assert_eq!(Some(&log_id(1, 1, 2)), ids.purged());
        assert_eq!(vec![log_id(1, 1, 3), log_id(2, 1, 6)], ids.key_log_ids());
    }

    // 2 elements: Purge at boundary between leaders
    {
        let mut ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3), log_id(2, 1, 6)]);
        ids.purge(&log_id(1, 1, 3));
        assert_eq!(Some(&log_id(1, 1, 3)), ids.purged());
        assert_eq!(vec![log_id(2, 1, 6)], ids.key_log_ids());
    }

    // 2 elements: Purge within second leader's range
    {
        let mut ids = LogIdList::<UtClid>::new(None, vec![log_id(1, 1, 3), log_id(2, 1, 6)]);
        ids.purge(&log_id(2, 1, 5));
        assert_eq!(Some(&log_id(2, 1, 5)), ids.purged());
        assert_eq!(vec![log_id(2, 1, 6)], ids.key_log_ids());
    }

    Ok(())
}

#[test]
fn test_get_key_log_ids_single_log() {
    UTConfig::<()>::run(async {
        // Single log: [(1,0)]
        let logs = vec![log_id(1, 1, 0)];
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(1, 1, 0), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 0)], result);
    });
}

#[test]
fn test_get_key_log_ids_all_same_leader() {
    UTConfig::<()>::run(async {
        // All same leader: [(1,0), (1,1), (1,2)]
        // Expected: [(1,2)] - last of leader 1
        // This tests Case AA with empty res (None branch)
        let logs = vec![log_id(1, 1, 0), log_id(1, 1, 1), log_id(1, 1, 2)];
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(1, 1, 2), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 2)], result);
    });
}

#[test]
fn test_get_key_log_ids_two_adjacent_leaders() {
    UTConfig::<()>::run(async {
        // Two adjacent logs with different leaders: [(1,0), (2,1)]
        // Expected: [(1,0), (2,1)]
        let logs = vec![log_id(1, 1, 0), log_id(2, 1, 1)];
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(2, 1, 1), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 0), log_id(2, 1, 1)], result);
    });
}

#[test]
fn test_get_key_log_ids_case_aac() {
    UTConfig::<()>::run(async {
        // Case AAC: first.leader == mid.leader != last.leader
        // Logs: [(1,0), (1,1), (2,2)]
        // Expected: [(1,1), (2,2)]
        let logs = vec![log_id(1, 1, 0), log_id(1, 1, 1), log_id(2, 1, 2)];
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(2, 1, 2), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 1), log_id(2, 1, 2)], result);
    });
}

#[test]
fn test_get_key_log_ids_case_acc() {
    UTConfig::<()>::run(async {
        // Case ACC: first.leader != mid.leader == last.leader
        // This is the bug case! Must search both halves.
        // Logs: [(1,0), (2,1), (2,2), (2,3)]
        // Expected: [(1,0), (2,3)]
        let logs = vec![log_id(1, 1, 0), log_id(2, 1, 1), log_id(2, 1, 2), log_id(2, 1, 3)];
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(2, 1, 3), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 0), log_id(2, 1, 3)], result);
    });
}

#[test]
fn test_get_key_log_ids_case_abc() {
    UTConfig::<()>::run(async {
        // Case ABC: first.leader != mid.leader != last.leader
        // Logs: [(1,0), (2,1), (3,2)]
        // Expected: [(1,0), (2,1), (3,2)]
        let logs = vec![log_id(1, 1, 0), log_id(2, 1, 1), log_id(3, 1, 2)];
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(3, 1, 2), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 0), log_id(2, 1, 1), log_id(3, 1, 2)], result);
    });
}

#[test]
fn test_get_key_log_ids_many_same_leader() {
    UTConfig::<()>::run(async {
        // Many logs from same leader: [(1,0), (2,1), (2,2), (2,3), (2,4)]
        // Expected: [(1,0), (2,4)] - last of each leader
        // This tests Case ACC with multiple logs in right half
        let logs = vec![
            log_id(1, 1, 0),
            log_id(2, 1, 1),
            log_id(2, 1, 2),
            log_id(2, 1, 3),
            log_id(2, 1, 4),
        ];
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(2, 1, 4), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 0), log_id(2, 1, 4)], result);
    });
}

#[test]
fn test_get_key_log_ids_three_leaders() {
    UTConfig::<()>::run(async {
        // Three leaders with varying counts: [(1,0), (2,1), (2,2), (2,3), (3,4), (3,5)]
        // Expected: [(1,0), (2,3), (3,5)]
        let logs = vec![
            log_id(1, 1, 0),
            log_id(2, 1, 1),
            log_id(2, 1, 2),
            log_id(2, 1, 3),
            log_id(3, 1, 4),
            log_id(3, 1, 5),
        ];
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(3, 1, 5), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 0), log_id(2, 1, 3), log_id(3, 1, 5)], result);
    });
}

#[test]
fn test_get_key_log_ids_long_same_leader() {
    UTConfig::<()>::run(async {
        // Many logs from same leader: [(1,0), (1,1), ..., (1,9)]
        // Expected: [(1,9)]
        // Endpoints with the same leader cover the whole range, so no entry is read from storage.
        let logs: Vec<_> = (0..10).map(|i| log_id(1, 1, i)).collect();
        let mut reader = MockLogReader::new(logs);

        let result = LogIdList::get_key_log_ids(log_id(1, 1, 0)..=log_id(1, 1, 9), &mut reader).await.unwrap();

        assert_eq!(vec![log_id(1, 1, 9)], result);
        assert!(reader.reads.is_empty(), "reads: {:?}", reader.reads);
    });
}

/// Near `u64::MAX`, the sum of two endpoint indexes overflows `u64`, while every index the search
/// reads is in the range.
#[test]
fn test_get_key_log_ids_near_u64_max() {
    UTConfig::<()>::run(async {
        let base = u64::MAX - 20;

        // Leader 1 at base..=base+3, leader 2 at base+4..=base+5, leader 3 at base+6..=base+9
        let logs: Vec<_> = (0..10)
            .map(|i| match i {
                0..=3 => log_id(1, 1, base + i),
                4..=5 => log_id(2, 1, base + i),
                _ => log_id(3, 1, base + i),
            })
            .collect();
        let mut reader = MockLogReader::new(logs);

        let range = log_id(1, 1, base)..=log_id(3, 1, base + 9);
        let result = LogIdList::get_key_log_ids(range, &mut reader).await.unwrap();

        assert_eq!(
            vec![log_id(1, 1, base + 3), log_id(2, 1, base + 5), log_id(3, 1, base + 9)],
            result
        );
        assert!(
            reader.reads.iter().all(|i| (base..=base + 9).contains(i)),
            "reads: {:?}",
            reader.reads
        );
    });
}

/// The mock reader serves a lookup at `u64::MAX`, the one index without an exclusive end.
#[test]
fn test_mock_log_reader_reads_u64_max() {
    UTConfig::<()>::run(async {
        let mut reader = MockLogReader::new(vec![log_id(1, 1, u64::MAX)]);

        let entry = reader.try_get_log_entry(u64::MAX).await.unwrap();

        assert_eq!(Some(EntryOf::<UTConfig>::new_blank(log_id(1, 1, u64::MAX))), entry);
        assert_eq!(vec![u64::MAX], reader.reads);
    });
}

thread_local! {
    /// The number of `CountedLeaderId` clones made on this thread.
    static LEADER_ID_CLONES: Cell<usize> = const { Cell::new(0) };
}

/// A committed leader id that is not `Copy` and counts its clones.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct CountedLeaderId(u64);

impl Clone for CountedLeaderId {
    fn clone(&self) -> Self {
        LEADER_ID_CLONES.with(|n| n.set(n.get() + 1));
        Self(self.0)
    }
}

impl std::fmt::Display for CountedLeaderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "L{}", self.0)
    }
}

/// The ends of each batch move into the list, so extending it clones no leader id, and it stores
/// the same boundaries as before: for an empty batch, a single log, a batch that continues the
/// last leader, and a batch of a new leader.
#[test]
fn test_extend_from_same_leader_moves_the_ends() {
    let lid = |leader: u64, index: u64| LogId::new(CountedLeaderId(leader), index);
    let batch = |leader: u64, first: u64, last: u64| (first..=last).map(|i| lid(leader, i)).collect::<Vec<_>>();
    let clones = || LEADER_ID_CLONES.with(|n| n.get());

    let mut ids = LogIdList::<CountedLeaderId>::default();
    let cases = [
        (vec![], vec![]),
        (batch(1, 2, 2), vec![lid(1, 2)]),
        (batch(1, 3, 4), vec![lid(1, 4)]),
        (batch(2, 5, 7), vec![lid(1, 4), lid(2, 7)]),
    ];
    for (new_ids, want) in cases {
        let before = clones();
        ids.extend_from_same_leader(new_ids);
        assert_eq!(before, clones(), "extending clones no leader id");
        assert_eq!(want, ids.key_log_ids());
    }

    let found = [2, 4, 5, 7, 8].map(|index| ids.get(index));
    let want = [Some(lid(1, 2)), Some(lid(1, 4)), Some(lid(2, 5)), Some(lid(2, 7)), None];
    assert_eq!(want, found);
}

/// A log that ends at `u64::MAX` can be purged and read: the index has no successor, so the list
/// compares indexes instead of computing the next one.
#[test]
fn test_log_id_list_purge_and_get_at_u64_max() {
    let max = u64::MAX;

    let mut ids = LogIdList::new(Some(log_id(1, 1, max - 3)), [log_id(1, 1, max)]);
    ids.purge(&log_id(1, 1, max - 2));

    assert_eq!(Some(&log_id(1, 1, max - 2)), ids.purged());
    assert_eq!(Some(&log_id(1, 1, max)), ids.last());
    assert_eq!(Some(log_id(1, 1, max - 1)), ids.get(max - 1));

    ids.purge(&log_id(1, 1, max));

    assert_eq!(Some(&log_id(1, 1, max)), ids.purged());
    assert_eq!(Some(&log_id(1, 1, max)), ids.last());
    assert_eq!(Some(log_id(1, 1, max)), ids.get(max));
    assert_eq!(None, ids.get(max - 1));
}
