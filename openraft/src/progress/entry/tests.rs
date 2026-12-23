use validit::Validate;

use crate::LogId;
use crate::RaftState;
use crate::engine::EngineConfig;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::log_id_range::LogIdRange;
use crate::progress::VecProgressEntry;
use crate::progress::entry::ProgressEntry;
use crate::progress::inflight::Inflight;
use crate::progress::inflight_id::InflightId;
use crate::progress::stream_id::StreamId;
use crate::type_config::alias::LeaderIdOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::vote::RaftLeaderIdExt;

fn log_id(index: u64) -> LogIdOf<UTConfig> {
    LogId {
        leader_id: LeaderIdOf::<UTConfig>::new_committed(1, 1),
        index,
    }
}

fn inflight_probe(prev_index: u64, last_index: u64) -> Inflight<UTConfig> {
    Inflight::probe(Some(log_id(prev_index)), Some(log_id(last_index)), InflightId::new(0))
}

#[test]
fn test_is_log_range_inflight() -> anyhow::Result<()> {
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
    assert_eq!(false, pe.is_log_range_inflight(&log_id(2)));

    pe.data.inflight = inflight_probe(2, 4);
    assert_eq!(false, pe.is_log_range_inflight(&log_id(1)));
    assert_eq!(false, pe.is_log_range_inflight(&log_id(2)));
    assert_eq!(true, pe.is_log_range_inflight(&log_id(3)));
    assert_eq!(true, pe.is_log_range_inflight(&log_id(4)));
    assert_eq!(true, pe.is_log_range_inflight(&log_id(5)));

    pe.data.inflight = Inflight::snapshot(InflightId::new(0));
    assert_eq!(false, pe.is_log_range_inflight(&log_id(5)));

    // LogsSince: all logs after prev are inflight
    pe.data.inflight = Inflight::logs_since(Some(log_id(2)), InflightId::new(0));
    assert_eq!(false, pe.is_log_range_inflight(&log_id(1)));
    assert_eq!(false, pe.is_log_range_inflight(&log_id(2)));
    assert_eq!(true, pe.is_log_range_inflight(&log_id(3)));
    assert_eq!(true, pe.is_log_range_inflight(&log_id(100)));

    // Clear: the replication task may still read any log after prev for the dropped plan
    let clear = Inflight::logs_since(Some(log_id(2)), InflightId::new(0)).into_clear(InflightId::new(1));
    pe.data.inflight = clear.unwrap();
    assert_eq!(false, pe.is_log_range_inflight(&log_id(2)));
    assert_eq!(true, pe.is_log_range_inflight(&log_id(3)));
    assert_eq!(true, pe.is_log_range_inflight(&log_id(100)));

    Ok(())
}

#[test]
fn test_update_matching() -> anyhow::Result<()> {
    let engine_config = EngineConfig::new_default(1);

    // A probe is one request: the first ack carrying an entry completes it.
    {
        let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
        pe.data.inflight = inflight_probe(5, 10);

        pe.new_updater(&engine_config).update_matching(Some(log_id(6)), InflightId::new(0));
        assert_eq!(Inflight::None, pe.data.inflight);
        assert_eq!(Some(&log_id(6)), pe.matching());
        assert_eq!(20, pe.data.searching_end);
        assert!(pe.validate().is_ok());
    }

    // A response acknowledging prev completes the probe.
    {
        let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
        pe.matching = Some(log_id(5));
        pe.data.inflight = inflight_probe(5, 10);

        pe.new_updater(&engine_config).update_matching(Some(log_id(5)), InflightId::new(0));
        assert_eq!(Inflight::None, pe.data.inflight);
        assert_eq!(Some(&log_id(5)), pe.matching());
        assert!(pe.validate().is_ok());
    }

    // A local progress update acknowledges its entire range immediately.
    {
        let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
        pe.data.inflight = inflight_probe(5, 10);

        pe.new_updater(&engine_config).update_matching(Some(log_id(10)), InflightId::new(0));
        assert_eq!(Inflight::None, pe.data.inflight);
        assert_eq!(Some(&log_id(10)), pe.matching());
        assert_eq!(20, pe.data.searching_end);
        assert!(pe.validate().is_ok());
    }

    // `searching_end` should be updated
    {
        let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
        pe.matching = Some(log_id(6));
        pe.data.inflight = inflight_probe(6, 20);
        assert!(pe.validate().is_ok());

        pe.new_updater(&engine_config).update_matching(Some(log_id(20)), InflightId::new(0));
        assert_eq!(21, pe.data.searching_end);
        assert!(pe.validate().is_ok());
    }

    Ok(())
}

#[test]
fn test_update_conflicting() -> anyhow::Result<()> {
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
    pe.matching = Some(log_id(3));
    pe.data.inflight = inflight_probe(5, 10);

    let engine_config = EngineConfig::new_default(1);
    let applied = pe.new_updater(&engine_config).update_conflicting(5, Some(InflightId::new(0)));

    assert!(applied);
    assert_eq!(Inflight::None, pe.data.inflight);
    assert_eq!(Some(&log_id(3)), pe.matching());
    assert_eq!(5, pe.data.searching_end);
    assert!(pe.validate().is_ok());

    Ok(())
}

#[test]
fn test_update_conflicting_reports_whether_it_applied() -> anyhow::Result<()> {
    let engine_config = EngineConfig::new_default(1);
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
    pe.data.inflight = inflight_probe(10, 15);

    tracing::info!("a conflict for another request leaves the entry unchanged");
    {
        let expected = pe.clone();

        let applied = pe.new_updater(&engine_config).update_conflicting(10, Some(InflightId::new(1)));

        assert!(!applied);
        assert_eq!(expected, pe);
        assert!(pe.validate().is_ok());
    }

    tracing::info!(
        conflict = 8,
        "a heartbeat conflict narrows the range and keeps the request"
    );
    {
        let applied = pe.new_updater(&engine_config).update_conflicting(8, None);

        assert!(applied);
        assert_eq!(inflight_probe(10, 15), pe.data.inflight);
        assert_eq!(8, pe.data.searching_end);
        assert!(pe.validate().is_ok());
    }

    tracing::info!(
        conflict = 10,
        "a conflict beyond searching_end only completes the request"
    );
    {
        let applied = pe.new_updater(&engine_config).update_conflicting(10, Some(InflightId::new(0)));

        assert!(applied);
        assert_eq!(Inflight::None, pe.data.inflight);
        assert_eq!(8, pe.data.searching_end);
        assert!(pe.validate().is_ok());
    }

    Ok(())
}

/// A permitted reversion drops the operation in flight, so that an answer that the follower sent
/// before it lost its log acknowledges nothing. A clear stays: no follower answers it.
#[test]
fn test_update_conflicting_reversion_drops_the_operation_in_flight() -> anyhow::Result<()> {
    let mut engine_config = EngineConfig::new_default(1);
    engine_config.allow_log_reversion = true;

    let clear = inflight_probe(5, 9).into_clear(InflightId::new(1)).unwrap();
    let cases = [
        (inflight_probe(5, 9), Inflight::None),
        (
            Inflight::logs_since(Some(log_id(5)), InflightId::new(0)),
            Inflight::None,
        ),
        (Inflight::snapshot(InflightId::new(0)), Inflight::None),
        (clear, clear),
    ];

    for (inflight, kept) in cases {
        let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 10);
        pe.matching = Some(log_id(5));
        pe.data.inflight = inflight;

        tracing::info!(%inflight, conflict = 5, "a heartbeat conflict at matching resets the entry");
        {
            let applied = pe.new_updater(&engine_config).update_conflicting(5, None);

            assert!(applied);
            let expected = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 5).with_inflight(kept);
            assert_eq!(expected, pe);
            assert!(pe.validate().is_ok());
        }

        tracing::info!(inflight_id = 0, "an answer of the dropped operation changes nothing");
        {
            let expected = pe.clone();

            pe.new_updater(&engine_config).update_matching(Some(log_id(9)), InflightId::new(0));

            assert_eq!(expected, pe);
        }
    }

    Ok(())
}

/// The one-shot reversion permission of a target is used only by a conflict that reverts
/// `matching`.
#[test]
fn test_update_conflicting_uses_the_one_shot_permission_only_to_revert() -> anyhow::Result<()> {
    let engine_config = EngineConfig::new_default(1);
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 10);
    pe.matching = Some(log_id(5));
    pe.data.inflight = inflight_probe(5, 9);
    pe.data.allow_log_reversion = true;

    tracing::info!(
        conflict = 7,
        "a conflict above matching keeps the permission and the probe"
    );
    {
        let mut expected = pe.clone();
        expected.data.searching_end = 7;

        let applied = pe.new_updater(&engine_config).update_conflicting(7, None);

        assert!(applied);
        assert_eq!(expected, pe);
    }

    tracing::info!(
        conflict = 6,
        "a conflict right after matching keeps the permission and the probe"
    );
    {
        let mut expected = pe.clone();
        expected.data.searching_end = 6;

        let applied = pe.new_updater(&engine_config).update_conflicting(6, None);

        assert!(applied);
        assert_eq!(expected, pe);
    }

    tracing::info!(
        conflict = 5,
        "a conflict at matching uses the permission and drops the probe"
    );
    {
        let applied = pe.new_updater(&engine_config).update_conflicting(5, None);

        assert!(applied);
        let expected = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 5);
        assert_eq!(expected, pe);
    }

    Ok(())
}

#[test]
fn test_validate_rejects_malformed_entries() -> anyhow::Result<()> {
    tracing::info!(
        matching = 5,
        searching_end = 5,
        "reject a search range that excludes matching"
    );
    {
        let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 5);
        pe.matching = Some(log_id(5));

        assert!(pe.validate().is_err(), "matching.next_index(6) > searching_end(5)");
    }

    tracing::info!(prev = 15, last = 10, "reject a probe whose range ends before its prev");
    {
        let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
        pe.data.inflight = Inflight::Probe {
            log_id_range: LogIdRange::new(Some(log_id(15)), Some(log_id(10))),
            inflight_id: InflightId::new(0),
        };

        assert!(pe.validate().is_err(), "prev(15) > last(10)");
    }

    tracing::info!(matching = 12, prev = 10, "reject a probe whose prev is below matching");
    {
        let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
        pe.matching = Some(log_id(12));
        pe.data.inflight = inflight_probe(10, 15);

        assert!(pe.validate().is_err(), "matching(12) > prev(10)");
    }

    Ok(())
}

fn new_raft_state(purge_upto: u64, snap_last: u64, last: u64) -> RaftState<UTConfig> {
    let mut st = RaftState::new(0);

    // TODO: setup log_ids

    st.purge_upto = Some(log_id(purge_upto));
    st.snapshot_meta = SnapshotMetaOf::<UTConfig> {
        last_log_id: Some(log_id(snap_last)),
        last_membership: StoredMembershipOf::<UTConfig>::default(),
        last_timestamp: Default::default(),
    };

    st.log_ids = LogIdList::new(None, [log_id(purge_upto - 1), log_id(last)]);

    st
}

#[test]
fn test_next_send_inflight_busy() -> anyhow::Result<()> {
    // There is already inflight data, return it in an Error
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
    pe.data.inflight = inflight_probe(10, 11);

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Err(&inflight_probe(10, 11)), res);

    // A clear waits for the replication task: no other plan starts before it answers
    let clear = inflight_probe(10, 11).into_clear(InflightId::new(1)).unwrap();
    pe.data.inflight = clear;

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Err(&clear), res);

    Ok(())
}

#[test]
fn test_next_send_snapshot_matching_purged() -> anyhow::Result<()> {
    //    matching,end
    //    4,5
    //    v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // Pipeline regime (matching.next_index() == searching_end): the matching point is
    // known to be 4, but the logs the follower needs next (5..=6) are purged.
    // Snapshot condition 1.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 5);
    pe.matching = Some(log_id(4));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&Inflight::snapshot(InflightId::new(1))), res);

    Ok(())
}

#[test]
fn test_next_send_snapshot_search_range_purged() -> anyhow::Result<()> {
    //    matching,end
    //    4 6
    //    v-v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // Probing regime: every candidate matching position (4, 5) lies strictly below
    // the purge boundary (6). Snapshot condition 1.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 6);
    pe.matching = Some(log_id(4));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&Inflight::snapshot(InflightId::new(1))), res);

    Ok(())
}

#[test]
fn test_next_send_probe_at_purge_boundary() -> anyhow::Result<()> {
    //    matching,end
    //    4  7
    //    v--v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // searching_end == purge_upto_next: the purge boundary (6) is itself still a
    // candidate matching position. The purge is only scheduled here, as when it waits for
    // replication: the log id at 6 comes from the leader's log ids, not from the snapshot,
    // which ends at 10. Probe with prev at the boundary instead of falling back to a snapshot.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 7);
    pe.matching = Some(log_id(4));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(6, 20).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_probe_clamped_to_purge_boundary() -> anyhow::Result<()> {
    //    matching,end
    //    4              20
    //    v--------------v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // The binary-search midpoint, calc_mid(5, 20) = 5, is below the purge boundary;
    // the probe start is clamped up to the boundary: prev = log id 6.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
    pe.matching = Some(log_id(4));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(6, 20).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_probe_clamped_to_purge_boundary_near_max_index() -> anyhow::Result<()> {
    //  matching=None                end
    //                               MAX
    //                               v
    // -------------+---------------+--->
    //              purged/snap     last
    //              MAX-4           MAX-1
    //
    // `MAX` is `u64::MAX`. The binary-search midpoint, calc_mid(0, MAX), is below the purge
    // boundary, so the probe starts at MAX-3. `start + max_entries` would exceed `MAX`; the probe
    // ends at the local tail: prev = log id MAX-4, last = log id MAX-1.
    let max = u64::MAX;
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), max);

    let res = pe.next_send(&mut new_raft_state(max - 4, max - 4, max - 1), 8);
    assert_eq!(Ok(&inflight_probe(max - 4, max - 1).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_pipeline_at_purge_boundary() -> anyhow::Result<()> {
    //      matching,end
    //      6,7
    //      v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // matching.next_index() == searching_end, enter pipeline mode
    // (the matching point is exactly the purge boundary: nothing needed is purged)
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 7);
    pe.matching = Some(log_id(6));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(
        Ok(&Inflight::logs_since(Some(log_id(6)), InflightId::new(1))),
        res,
        "pipeline mode: matching.next == searching_end"
    );

    Ok(())
}

#[test]
fn test_next_send_probe_from_matching_next_short_range() -> anyhow::Result<()> {
    //      matching,end
    //      6, 8
    //      v--v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // Probing: the search range [7, 8) is too narrow for a non-zero binary-search
    // offset, so the probe starts right after matching: prev = log id 6.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 8);
    pe.matching = Some(log_id(6));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(6, 20).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_probe_from_matching_next_wide_range() -> anyhow::Result<()> {
    //      matching,end
    //      6,           20
    //      v------------v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // Probing: calc_mid(7, 20) = 7 (offset (20-7)/16*8 = 0), so the probe still
    // starts right after matching: prev = log id 6.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
    pe.matching = Some(log_id(6));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(6, 20).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_probe_from_matching_next_above_boundary() -> anyhow::Result<()> {
    //       matching,end
    //       7,          20
    //       v-----------v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // Probing with matching above the purge boundary: no clamping is involved;
    // the probe starts right after matching: prev = log id 7.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
    pe.matching = Some(log_id(7));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(7, 20).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_pipeline_above_purge_boundary() -> anyhow::Result<()> {
    //          matching,end
    //          7,8
    //          v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // matching.next_index() == searching_end, enter pipeline mode
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 8);
    pe.matching = Some(log_id(7));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(
        Ok(&Inflight::logs_since(Some(log_id(7)), InflightId::new(1))),
        res,
        "pipeline mode: matching.next == searching_end"
    );

    Ok(())
}

#[test]
fn test_next_send_pipeline_caught_up() -> anyhow::Result<()> {
    //                   matching,end
    //                   20,21
    //                   v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // matching.next_index() == searching_end, enter pipeline mode
    // (even though follower is fully caught up: an empty open-ended stream is valid)
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21);
    pe.matching = Some(log_id(20));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(
        Ok(&Inflight::logs_since(Some(log_id(20)), InflightId::new(1))),
        res,
        "pipeline mode: fully caught up"
    );

    Ok(())
}

#[test]
fn test_next_send_probe_partial_ack_recomputes_midpoint() -> anyhow::Result<()> {
    //       matching,end
    //       4                                                   101
    //       v---------------------------------------------------v
    // -----+------+---------------------------------------------+--->
    //      purged snap                                         last
    //      6      10                                            100
    //
    // The engine proposes at most 8 entries. Storage may put only a prefix in the single probe
    // RPC, so acknowledging that prefix must complete the inflight and make the next call
    // recompute a midpoint instead of draining the old range.
    let engine_config = EngineConfig::new_default(1);
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 101);
    pe.matching = Some(log_id(4));
    let mut state = new_raft_state(6, 10, 100);

    let res = pe.next_send(&mut state, 8);
    assert_eq!(Ok(&inflight_probe(52, 60).with_id(1)), res);

    // The log reader returned just the first entry from (52, 60].
    pe.new_updater(&engine_config).update_matching(Some(log_id(53)), InflightId::new(1));
    assert_eq!(Inflight::None, pe.data.inflight);
    assert_eq!(Some(&log_id(53)), pe.matching());

    let res = pe.next_send(&mut state, 8);
    assert_eq!(
        Ok(&inflight_probe(69, 77).with_id(2)),
        res,
        "next probe recomputes the midpoint instead of draining (53, 60]"
    );

    Ok(())
}

#[test]
fn test_next_send_fully_purged_unknown_follower() -> anyhow::Result<()> {
    //                     end
    //                     21
    //                     v
    // ----------------+--->
    //     purged/snap/last
    //                20
    //
    // matching = None; probing, but the leader log is fully purged
    // (purge_upto == last_log == 20): there is no entry for a probe to carry.
    // Snapshot condition 2.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21);

    let res = pe.next_send(&mut new_raft_state(20, 20, 20), 100);
    assert_eq!(Ok(&Inflight::snapshot(InflightId::new(1))), res);

    Ok(())
}

#[test]
fn test_next_send_not_pipeline_when_gap_exists() -> anyhow::Result<()> {
    //       matching  searching_end
    //       7         20
    //       v---------v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // NOT pipeline mode: matching.next_index() != searching_end — the exact matching
    // point is not determined yet, so this is a Probe, not a LogsSince stream.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);
    pe.matching = Some(log_id(7));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(7, 20).with_id(1)), res, "not pipeline: gap exists");

    Ok(())
}

#[test]
fn test_next_send_not_pipeline_without_matching() -> anyhow::Result<()> {
    //  matching=None  searching_end
    //                 20
    //                 v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // NOT pipeline mode: no matching yet.
    // calc_mid(0, 20) = 0 + 20/16*8 = 8, so the probe starts at 8: prev = log id 7.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 20);

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(7, 20).with_id(1)), res, "not pipeline: no matching");

    Ok(())
}

#[test]
fn test_next_send_tries_initial_leader_entry_before_binary_search() -> anyhow::Result<()> {
    let config = EngineConfig::new_default(1);
    let mut state = new_raft_state(6, 10, 20);
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21).with_probe_start(17);
    let expected = inflight_probe(16, 20).with_id(1);
    let actual = pe.next_send(&mut state, 100);
    assert_eq!(Ok(&expected), actual);
    assert_eq!(None, pe.data.probe_start);

    let mut updater = pe.new_updater(&config);
    updater.update_conflicting(16, Some(InflightId::new(1)));
    let expected = inflight_probe(7, 20).with_id(2);
    let actual = pe.next_send(&mut state, 100);
    assert_eq!(Ok(&expected), actual);
    Ok(())
}

#[test]
fn test_next_send_probe_start_clamped_to_purge_boundary() -> anyhow::Result<()> {
    //   probe            end
    //   3                21
    //   v                v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // Entries up to 6 are purged, so the probe starts at the purge boundary: prev = log id 6.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21).with_probe_start(3);

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(6, 20).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_probe_start_limited_by_max_entries() -> anyhow::Result<()> {
    //                 probe,end
    //                 17,21
    //                 v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // The probe carries at most `max_entries` entries: (16, 18].
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21).with_probe_start(17);

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 2);
    assert_eq!(Ok(&inflight_probe(16, 18).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_probe_start_near_max_index() -> anyhow::Result<()> {
    //                   probe,end
    //                   MAX-1
    //                   v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    MAX-1
    //
    // `MAX` is `u64::MAX`. The probe tries the last log first, as for a new leader's noop entry.
    // `start + max_entries` would exceed `MAX`; the probe ends at the local tail: (MAX-2, MAX-1].
    let max = u64::MAX;
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), max - 1).with_probe_start(max - 1);

    let res = pe.next_send(&mut new_raft_state(6, 10, max - 1), 8);
    assert_eq!(Ok(&inflight_probe(max - 2, max - 1).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_probe_start_at_searching_end() -> anyhow::Result<()> {
    //                  probe,end
    //                  18
    //                  v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // A probe may start at `searching_end`: its `prev`, log id 17, is still a candidate
    // matching position.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 18).with_probe_start(18);

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(17, 20).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_probe_start_without_entries_falls_back_to_binary_search() -> anyhow::Result<()> {
    //                    probe,end
    //                    21
    //                    v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // No entry follows the probe position, so the probe is dropped and binary search runs:
    // calc_mid(0, 21) = 8, so prev = log id 7.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21).with_probe_start(21);

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(7, 20).with_id(1)), res);
    assert_eq!(None, pe.data.probe_start);

    Ok(())
}

#[test]
fn test_next_send_snapshot_consumes_probe_start() -> anyhow::Result<()> {
    //   probe,end
    //   3,5
    //   v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // Every candidate matching position is purged, which is snapshot condition 1.
    let engine_config = EngineConfig::new_default(1);
    let mut state = new_raft_state(6, 10, 20);
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 5).with_probe_start(3);

    tracing::info!("the snapshot replaces the probe and drops it");
    {
        let res = pe.next_send(&mut state, 100);
        assert_eq!(Ok(&Inflight::snapshot(InflightId::new(1))), res);
        assert_eq!(None, pe.data.probe_start);
    }

    tracing::info!(
        snapshot_last = 10,
        "after the snapshot ack, stream logs instead of probing again"
    );
    {
        pe.new_updater(&engine_config).update_matching(Some(log_id(10)), InflightId::new(1));

        let res = pe.next_send(&mut state, 100);
        assert_eq!(Ok(&Inflight::logs_since(Some(log_id(10)), InflightId::new(2))), res);
    }

    Ok(())
}

#[test]
fn test_next_send_skips_probe_start_beyond_searching_end() -> anyhow::Result<()> {
    //             end probe
    //             10  17
    //             v   v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // matching = None. The probe was chosen while `searching_end` was 21.
    let engine_config = EngineConfig::new_default(1);
    let mut state = new_raft_state(6, 10, 20);
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21).with_probe_start(17);

    tracing::info!(
        conflict = 10,
        "a heartbeat conflict lowers searching_end below the pending probe"
    );
    {
        pe.new_updater(&engine_config).update_conflicting(10, None);
        assert_eq!(10, pe.data.searching_end);
    }

    tracing::info!("skip the probe that is known to conflict and run binary search");
    {
        // calc_mid(0, 10) = 0, raised to the purge boundary: prev = log id 6.
        let res = pe.next_send(&mut state, 100);
        assert_eq!(Ok(&inflight_probe(6, 20).with_id(1)), res);
        assert_eq!(None, pe.data.probe_start);
    }

    Ok(())
}

#[test]
fn test_next_send_probe_from_mid_of_search_range() -> anyhow::Result<()> {
    //    matching,end
    //    4               21
    //    v---------------v
    // -----+------+-----+--->
    //      purged snap  last
    //      6      10    20
    //
    // The search range [5, 21) is wide enough for a non-zero binary-search offset:
    // calc_mid(5, 21) = 5 + 16/16*8 = 13. The probe starts from the midpoint,
    // not right after matching: prev = log id 12.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21);
    pe.matching = Some(log_id(4));

    let res = pe.next_send(&mut new_raft_state(6, 10, 20), 100);
    assert_eq!(Ok(&inflight_probe(12, 20).with_id(1)), res);

    Ok(())
}

#[test]
fn test_next_send_snapshot_fully_purged_matching_behind() -> anyhow::Result<()> {
    //          matching   end
    //          15         21
    //          v----------v
    // ----------------+--->
    //     purged/snap/last
    //                20
    //
    // Fully purged leader with a known lower bound (matching = 15): still probing
    // (matching.next_index() < searching_end) and still no entry to probe with.
    // Snapshot condition 2.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21);
    pe.matching = Some(log_id(15));

    let res = pe.next_send(&mut new_raft_state(20, 20, 20), 100);
    assert_eq!(Ok(&Inflight::snapshot(InflightId::new(1))), res);

    Ok(())
}

#[test]
fn test_next_send_pipeline_fully_purged_caught_up() -> anyhow::Result<()> {
    //             matching,end
    //             20,21
    //             v
    // ----------------+--->
    //     purged/snap/last
    //                20
    //
    // Fully purged leader with a fully caught-up follower: the matching point is
    // known, so this is pipeline, not probing — snapshot condition 2 must not fire.
    // An empty open-ended stream is valid.
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 21);
    pe.matching = Some(log_id(20));

    let res = pe.next_send(&mut new_raft_state(20, 20, 20), 100);
    assert_eq!(Ok(&Inflight::logs_since(Some(log_id(20)), InflightId::new(1))), res);

    Ok(())
}

#[test]
fn test_display() {
    let pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(3), 20);
    assert_eq!("{P(StreamId(3))[None, 20), inflight:None}", pe.to_string());

    let pe = ProgressEntry::<UTConfig>::testing_new(0, Some(log_id(5))).with_inflight(Inflight::Snapshot {
        inflight_id: InflightId::new(7),
    });
    assert_eq!(
        "{P(StreamId(0))[T1-N1.5, 6), inflight:Snapshot, inflight_id:7}",
        pe.to_string()
    );
}

/// `progress_mut()` gives `VecProgress` write access to the matching log ID.
#[test]
fn test_progress_mut_writes_matching() {
    let mut pe = ProgressEntry::<UTConfig>::empty(0, StreamId::new(0), 10);

    *pe.progress_mut() = Some(log_id(5));

    assert_eq!(Some(&log_id(5)), pe.matching());
}
