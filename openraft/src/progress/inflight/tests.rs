use validit::Validate;

use crate::LogId;
use crate::engine::testing::UTConfig;
use crate::log_id_range::LogIdRange;
use crate::progress::Inflight;
use crate::progress::inflight_id::InflightId;
use crate::type_config::alias::LeaderIdOf;
use crate::type_config::alias::LogIdOf;
use crate::vote::RaftLeaderIdExt;

fn log_id(index: u64) -> LogIdOf<UTConfig> {
    LogId {
        leader_id: LeaderIdOf::<UTConfig>::new_committed(1, 1),
        index,
    }
}

#[test]
fn test_inflight_create() -> anyhow::Result<()> {
    // Probe
    let l = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));
    assert_eq!(
        Inflight::Probe {
            log_id_range: LogIdRange::new(Some(log_id(5)), Some(log_id(10))),
            inflight_id: InflightId::new(1),
        },
        l
    );

    // Empty range
    let l = Inflight::<UTConfig>::probe(Some(log_id(11)), Some(log_id(10)), InflightId::new(1));
    assert_eq!(Inflight::None, l);
    assert!(l.is_none());

    // A probe has to carry an entry, so an empty range is no probe
    let l = Inflight::<UTConfig>::probe(Some(log_id(10)), Some(log_id(10)), InflightId::new(1));
    assert_eq!(Inflight::None, l);

    // Snapshot
    let l = Inflight::<UTConfig>::snapshot(InflightId::new(1));
    assert_eq!(
        Inflight::Snapshot {
            inflight_id: InflightId::new(1)
        },
        l
    );
    assert!(!l.is_none());

    Ok(())
}

#[test]
fn test_inflight_id() -> anyhow::Result<()> {
    let id = InflightId::new(3);

    assert_eq!(None, Inflight::<UTConfig>::None.inflight_id());
    let probe = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), id);
    assert_eq!(Some(id), probe.inflight_id());
    assert_eq!(
        Some(id),
        Inflight::<UTConfig>::logs_since(Some(log_id(5)), id).inflight_id()
    );
    assert_eq!(Some(id), Inflight::<UTConfig>::snapshot(id).inflight_id());

    // A clear has the ID of its own request.
    let clear = probe.into_clear(InflightId::new(4)).unwrap();
    assert_eq!(Some(InflightId::new(4)), clear.inflight_id());

    Ok(())
}

#[test]
fn test_inflight_is_xxx() -> anyhow::Result<()> {
    let l = Inflight::<UTConfig>::None;
    assert!(l.is_none());

    let l = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(0));
    assert!(l.is_probe());

    let l = Inflight::<UTConfig>::snapshot(InflightId::new(0));
    assert!(l.is_sending_snapshot());

    Ok(())
}

#[test]
fn test_inflight_ack() -> anyhow::Result<()> {
    // Update matching after a probe
    {
        let mut f = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));

        assert!(f.ack(Some(log_id(5)), InflightId::new(1)));
        assert_eq!(Inflight::<UTConfig>::None, f);
        assert!(!f.ack(Some(log_id(9)), InflightId::new(1)), "later acks are stale");

        let mut f = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));
        assert!(f.ack(Some(log_id(6)), InflightId::new(1)));
        assert_eq!(Inflight::<UTConfig>::None, f);
        assert!(!f.ack(Some(log_id(9)), InflightId::new(1)), "later acks are stale");
    }

    // The leader's local update acknowledges its entire range immediately.
    {
        let mut f = Inflight::<UTConfig>::probe(None, Some(log_id(10)), InflightId::new(1));
        assert!(f.ack(Some(log_id(10)), InflightId::new(1)));
        assert_eq!(Inflight::<UTConfig>::None, f);
    }

    // A response acknowledging the empty position completes a fresh learner's probe.
    {
        let mut f = Inflight::<UTConfig>::probe(None, Some(log_id(10)), InflightId::new(1));
        assert!(f.ack(None, InflightId::new(1)));
        assert_eq!(Inflight::<UTConfig>::None, f);
    }

    // Update matching when transmitting by snapshot
    {
        {
            let mut f = Inflight::<UTConfig>::snapshot(InflightId::new(1));
            let applied = f.ack(Some(log_id(5)), InflightId::new(1));
            assert!(applied, "matching snapshot ack should be applied");
            assert_eq!(Inflight::<UTConfig>::None, f, "valid ack");
        }
    }

    Ok(())
}

/// `ack` checks a probe's bounds only with `debug_assert!`, so this panic exists only in a
/// build with debug assertions.
#[cfg(debug_assertions)]
#[test]
fn test_inflight_ack_below_prev_log_id_panics() -> anyhow::Result<()> {
    let res = std::panic::catch_unwind(|| {
        let mut f = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));
        f.ack(Some(log_id(4)), InflightId::new(1));
    });
    tracing::info!("res: {:?}", res);
    assert!(res.is_err(), "non-matching ack < prev_log_id");

    Ok(())
}

/// `ack` checks a probe's bounds only with `debug_assert!`, so this panic exists only in a
/// build with debug assertions.
#[cfg(debug_assertions)]
#[test]
fn test_inflight_ack_above_last_log_id_panics() -> anyhow::Result<()> {
    let res = std::panic::catch_unwind(|| {
        let mut f = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));
        f.ack(Some(log_id(11)), InflightId::new(1));
    });
    tracing::info!("res: {:?}", res);
    assert!(res.is_err(), "non-matching ack > last_log_id");

    Ok(())
}

#[test]
fn test_inflight_conflict() -> anyhow::Result<()> {
    {
        let mut f = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));
        let applied = f.conflict(5, InflightId::new(1));
        assert!(applied, "matching conflict should be applied");
        assert_eq!(Inflight::<UTConfig>::None, f, "valid conflict");
    }

    Ok(())
}

#[test]
fn test_inflight_ack_inflight_id_mismatch() -> anyhow::Result<()> {
    // Probe: mismatched inflight_id should be ignored
    {
        let mut f = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));
        let original = f;

        let applied = f.ack(Some(log_id(7)), InflightId::new(2));
        assert!(!applied, "ack with mismatched inflight_id is stale");
        assert_eq!(original, f, "ack with mismatched inflight_id should be ignored");
    }

    // Snapshot: mismatched inflight_id should be ignored
    {
        let mut f = Inflight::<UTConfig>::snapshot(InflightId::new(1));
        let original = f;

        let applied = f.ack(Some(log_id(5)), InflightId::new(2));
        assert!(!applied, "snapshot ack with mismatched inflight_id is stale");
        assert_eq!(
            original, f,
            "snapshot ack with mismatched inflight_id should be ignored"
        );
    }

    Ok(())
}

#[test]
fn test_inflight_ack_none_is_stale() -> anyhow::Result<()> {
    // A log reversion can clear the inflight to `None` while acks queued before the reset are
    // still arriving (in pipeline mode many acks share one `InflightId`). Such an ack must be
    // reported as stale and ignored -- it must never panic, and it must not mutate the inflight.
    let mut f = Inflight::<UTConfig>::None;

    let applied = f.ack(Some(log_id(5)), InflightId::new(1));

    assert!(!applied, "ack on a cleared (None) inflight is stale");
    assert_eq!(Inflight::<UTConfig>::None, f, "stale ack must not mutate inflight");

    Ok(())
}

#[test]
fn test_inflight_conflict_inflight_id_mismatch() -> anyhow::Result<()> {
    // None: there is no request to match
    {
        let mut f = Inflight::<UTConfig>::None;

        let applied = f.conflict(7, InflightId::new(1));
        assert!(!applied, "conflict without an inflight request is stale");
        assert_eq!(Inflight::<UTConfig>::None, f);
    }

    // Probe: mismatched inflight_id should be ignored
    {
        let mut f = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));
        let original = f;

        let applied = f.conflict(7, InflightId::new(2));
        assert!(!applied, "conflict with mismatched inflight_id is stale");
        assert_eq!(original, f, "conflict with mismatched inflight_id should be ignored");
    }

    Ok(())
}

#[test]
fn test_inflight_validate() -> anyhow::Result<()> {
    let r = Inflight::Probe {
        log_id_range: LogIdRange::<UTConfig>::new(Some(log_id(5)), Some(log_id(4))),
        inflight_id: InflightId::new(1),
    };
    let res = r.validate();
    assert!(res.is_err(), "prev(5) > last(4)");

    Ok(())
}

#[test]
fn test_inflight_logs_since_create() -> anyhow::Result<()> {
    let l = Inflight::<UTConfig>::logs_since(Some(log_id(5)), InflightId::new(1));
    assert_eq!(
        Inflight::LogsSince {
            prev: Some(log_id(5)),
            inflight_id: InflightId::new(1),
        },
        l
    );
    assert!(!l.is_none());

    Ok(())
}

#[test]
fn test_inflight_logs_since_ack() -> anyhow::Result<()> {
    // LogsSince: ack updates prev to the acked log id
    {
        let mut f = Inflight::<UTConfig>::logs_since(Some(log_id(5)), InflightId::new(1));

        let applied = f.ack(Some(log_id(7)), InflightId::new(1));
        assert!(applied, "matching ack should be applied");
        assert_eq!(
            Inflight::<UTConfig>::logs_since(Some(log_id(7)), InflightId::new(1)),
            f,
            "ack should update prev"
        );

        let applied = f.ack(Some(log_id(10)), InflightId::new(1));
        assert!(applied, "a later ack of the same stream should be applied");
        assert_eq!(
            Inflight::<UTConfig>::logs_since(Some(log_id(10)), InflightId::new(1)),
            f,
            "ack should update prev again"
        );
    }

    // LogsSince: ack with mismatched inflight_id should be ignored
    {
        let mut f = Inflight::<UTConfig>::logs_since(Some(log_id(5)), InflightId::new(1));
        let original = f;

        let applied = f.ack(Some(log_id(7)), InflightId::new(2));
        assert!(!applied, "ack with mismatched inflight_id is stale");
        assert_eq!(original, f, "ack with mismatched inflight_id should be ignored");
    }

    Ok(())
}

#[test]
fn test_inflight_logs_since_conflict() -> anyhow::Result<()> {
    // LogsSince: conflict resets to None
    {
        let mut f = Inflight::<UTConfig>::logs_since(Some(log_id(5)), InflightId::new(1));

        let applied = f.conflict(5, InflightId::new(1));
        assert!(applied, "matching conflict should be applied");
        assert_eq!(Inflight::<UTConfig>::None, f, "conflict should reset to None");
    }

    // LogsSince: conflict with mismatched inflight_id should be ignored
    {
        let mut f = Inflight::<UTConfig>::logs_since(Some(log_id(5)), InflightId::new(1));
        let original = f;

        let applied = f.conflict(5, InflightId::new(2));
        assert!(!applied, "conflict with mismatched inflight_id is stale");
        assert_eq!(original, f, "conflict with mismatched inflight_id should be ignored");
    }

    Ok(())
}

#[test]
fn test_inflight_into_clear() -> anyhow::Result<()> {
    // A dropped log plan keeps the logs after its prev until the replication task answers
    let probe = Inflight::<UTConfig>::probe(Some(log_id(5)), Some(log_id(10)), InflightId::new(1));
    let logs_since = Inflight::<UTConfig>::logs_since(Some(log_id(5)), InflightId::new(1));
    for plan in [probe, logs_since] {
        let expected = Inflight::Clear {
            prev: Some(log_id(5)),
            inflight_id: InflightId::new(2),
        };
        assert_eq!(Some(expected), plan.into_clear(InflightId::new(2)));
    }

    // Nothing else turns into a clear; an existing clear still waits for its confirmation
    let snapshot = Inflight::<UTConfig>::snapshot(InflightId::new(1));
    let clear = logs_since.into_clear(InflightId::new(2)).unwrap();
    for other in [Inflight::None, snapshot, clear] {
        assert_eq!(None, other.into_clear(InflightId::new(3)));
    }

    Ok(())
}

#[test]
fn test_inflight_cleared() -> anyhow::Result<()> {
    let clear = Inflight::<UTConfig>::Clear {
        prev: Some(log_id(5)),
        inflight_id: InflightId::new(2),
    };

    // Only the answer to this clear ends it
    {
        let mut f = clear;
        assert!(!f.cleared(InflightId::new(1)), "an answer to an earlier clear is stale");
        assert_eq!(clear, f);

        assert!(f.cleared(InflightId::new(2)));
        assert_eq!(Inflight::<UTConfig>::None, f);
        assert!(!f.cleared(InflightId::new(2)), "a repeated answer is stale");
    }

    // A late ack or conflict of the dropped plan does not end it
    {
        let mut f = clear;
        assert!(!f.ack(Some(log_id(7)), InflightId::new(1)));
        assert!(!f.conflict(7, InflightId::new(1)));
        assert_eq!(clear, f);
    }

    // A plan is no clear
    {
        let mut f = Inflight::<UTConfig>::logs_since(Some(log_id(5)), InflightId::new(2));
        let original = f;
        assert!(!f.cleared(InflightId::new(2)));
        assert_eq!(original, f);
    }

    Ok(())
}

#[test]
fn test_display() {
    let inflight_id = InflightId::new(7);
    assert_eq!("None", Inflight::<UTConfig>::None.to_string());

    let probe = Inflight::<UTConfig>::Probe {
        log_id_range: LogIdRange::new(Some(log_id(5)), Some(log_id(10))),
        inflight_id,
    };
    assert_eq!("Probe:(T1-N1.5, T1-N1.10], inflight_id:7", probe.to_string());

    let logs_since = Inflight::<UTConfig>::LogsSince {
        prev: Some(log_id(5)),
        inflight_id,
    };
    assert_eq!(
        format!("LogsSince:{:?}, inflight_id:7", Some(log_id(5))),
        logs_since.to_string()
    );

    let snapshot = Inflight::<UTConfig>::Snapshot { inflight_id };
    assert_eq!("Snapshot, inflight_id:7", snapshot.to_string());

    let clear = Inflight::<UTConfig>::Clear {
        prev: None,
        inflight_id,
    };
    assert_eq!("Clear:None, inflight_id:7", clear.to_string());
}

/// Each `is_*()` predicate holds for its own variant only.
#[test]
fn test_variant_predicates() {
    let id = InflightId::new(1);
    let probe = Inflight::<UTConfig>::probe(None, Some(log_id(1)), id);
    let logs_since = Inflight::<UTConfig>::logs_since(None, id);
    let snapshot = Inflight::<UTConfig>::snapshot(id);
    let all = [&probe, &logs_since, &snapshot, &Inflight::None];

    assert_eq!([true, false, false, false], all.map(|x| x.is_probe()));
    assert_eq!([false, true, false, false], all.map(|x| x.is_logs_since()));
    assert_eq!([false, false, true, false], all.map(|x| x.is_sending_snapshot()));
}
