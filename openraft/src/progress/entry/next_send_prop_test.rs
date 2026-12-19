//! A property test of the replication progress search, `ProgressEntry::next_send()` with
//! `Updater::update_matching()` and `Updater::update_conflicting()`, against a model follower.
//!
//! The leader commits through `matching`, so a `matching` above the log that the follower shares
//! with the leader counts missing entries toward a quorum. The test builds a leader log of leader
//! runs, a follower log that shares a prefix of it and then holds entries of another leader, and a
//! purge boundary on the leader. It answers each send as the follower would, until the search
//! reaches the pipeline regime. The leader drops some probes before their answers, which arrive
//! later, while another operation is in flight.

use std::cmp::min;

use proptest::arbitrary::any;
use proptest::collection::vec;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::proptest;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;
use validit::Validate;

use crate::LogIdOptionExt;
use crate::RaftState;
use crate::engine::EngineConfig;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::progress::entry::ProgressEntry;
use crate::progress::inflight::Inflight;
use crate::progress::inflight_id::InflightId;
use crate::progress::stream_id::StreamId;
use crate::raft_state::LogStateReader;
use crate::type_config::alias::LogIdOf;

type C = UTConfig;

/// The most sends that a search takes for the generated cases: logs of at most 24 entries and up
/// to [`MAX_DROPS`] dropped probes. 100,000 cases took at most 19.
const MAX_SENDS: usize = 24;

/// The most probes that the leader drops in a case.
const MAX_DROPS: usize = 3;

/// A follower's answer to an operation.
#[derive(Debug, Clone)]
enum Answer {
    /// The follower holds the log through this log ID.
    Ack(Option<LogIdOf<C>>),
    /// The follower lacks the `prev` of the request, at this index.
    Conflict(u64),
}

#[derive(Debug, Clone)]
struct Case {
    /// The entry count of each leader of the leader log, in log order.
    run_lens: Vec<u64>,
    /// How many leading entries of the leader log the follower holds.
    shared: u64,
    /// How many entries of another leader the follower holds after them.
    diverged: u64,
    /// How many leading entries of the leader log the purge covers.
    purged: u64,
    /// Whether the purge has removed the entries already, or still waits.
    purge_done: bool,
    /// How many entries after the purged ones the snapshot also covers.
    snapshot_extra: u64,
    max_entries: u64,
    /// For each send: 0 drops a probe before its answer, 1 delivers the late answers of the
    /// dropped probes.
    events: Vec<u8>,
}

fn case() -> impl Strategy<Value = Case> {
    let shape = (
        vec(1u64..=6, 1..=4),
        0u64..=6,
        any::<bool>(),
        0u64..=3,
        1u64..=8,
        vec(0u8..4, MAX_SENDS),
    );
    shape.prop_flat_map(
        |(run_lens, diverged, purge_done, snapshot_extra, max_entries, events)| {
            let len = run_lens.iter().sum::<u64>();
            (0..=len, 0..=len).prop_map(move |(shared, purged)| Case {
                run_lens: run_lens.clone(),
                shared,
                diverged,
                purged,
                purge_done,
                snapshot_extra,
                max_entries,
                events: events.clone(),
            })
        },
    )
}

/// Returns the last log ID that `follower` shares with `leader`, the longest common prefix.
fn shared_log_id(leader: &[LogIdOf<C>], follower: &[LogIdOf<C>]) -> Option<LogIdOf<C>> {
    let common = leader.iter().zip(follower).take_while(|(l, f)| l == f).count();
    common.checked_sub(1).map(|last| leader[last])
}

/// Returns whether `follower` holds `prev`; every log holds the position before its first entry.
fn holds(follower: &[LogIdOf<C>], prev: &Option<LogIdOf<C>>) -> bool {
    prev.is_none_or(|prev| follower.get(prev.index as usize) == Some(&prev))
}

/// Delivers `answer` to the operation `inflight_id` of `entry`.
fn deliver(entry: &mut ProgressEntry<C>, config: &EngineConfig<C>, inflight_id: InflightId, answer: &Answer) {
    let mut updater = entry.new_updater(config);
    match answer {
        Answer::Ack(matching) => updater.update_matching(*matching, inflight_id),
        Answer::Conflict(index) => {
            updater.update_conflicting(*index, Some(inflight_id));
        }
    }
}

proptest! {
    /// Every answer keeps the progress valid and `matching` at or below the log that the follower
    /// shares with the leader. A snapshot is sent exactly when every candidate position is purged,
    /// or when a probe would carry no entry. A late answer of a dropped probe changes nothing. The
    /// search reaches the pipeline regime, at the exact shared log ID, within `MAX_SENDS` sends.
    #[test]
    fn prop_search_finds_the_shared_log_id(case in case()) {
        let leader = case
            .run_lens
            .iter()
            .enumerate()
            .flat_map(|(i, len)| std::iter::repeat_n(i as u64 + 1, *len as usize))
            .enumerate()
            .map(|(index, term)| log_id(term, 1, index as u64))
            .collect::<Vec<_>>();
        let len = leader.len() as u64;

        let mut follower = leader[..case.shared as usize].to_vec();
        let last_term = leader.last().map_or(1, |last| last.leader_id.term);
        follower.extend((case.shared..case.shared + case.diverged).map(|index| log_id(last_term, 2, index)));

        let purge_upto = case.purged.checked_sub(1).map(|last| leader[last as usize]);
        let snapshot_len = min(len, case.purged + case.snapshot_extra);

        let mut state = RaftState::<C>::new(1);
        let mut log_ids = LogIdList::default();
        log_ids.extend(leader.iter().copied());
        if let (true, Some(purge_upto)) = (case.purge_done, &purge_upto) {
            log_ids.purge(purge_upto);
        }
        state.log_ids = log_ids;
        state.purge_upto = purge_upto;

        let config = EngineConfig::<C>::new_default(1);
        let mut entry = ProgressEntry::<C>::empty(2, StreamId::new(0), len);
        // The answers of the dropped probes, which arrive late.
        let mut late: Vec<(InflightId, Answer)> = Vec::new();
        let mut drops = 0;

        for event in case.events.iter() {
            let probing = entry.matching().next_index() < entry.data.searching_end;
            let purge_next = state.purge_upto().next_index();
            let want_snapshot = entry.data.searching_end < purge_next || (probing && purge_next == len);

            let inflight = *entry.next_send(&mut state, case.max_entries).expect("nothing in flight");
            prop_assert_eq!(matches!(inflight, Inflight::Snapshot { .. }), want_snapshot, "{} sends {}", entry, inflight);

            // The late answers of dropped probes, delivered while this operation is in flight,
            // change nothing.
            if *event == 1 {
                for (inflight_id, answer) in late.drain(..) {
                    let before = entry.clone();
                    deliver(&mut entry, &config, inflight_id, &answer);
                    prop_assert_eq!(&entry, &before, "late {:?} of {}", answer, inflight_id);
                }
            }

            let (inflight_id, answer) = match inflight {
                Inflight::LogsSince { prev, .. } => {
                    prop_assert_eq!(prev, shared_log_id(&leader, &follower), "pipeline after {}", entry);
                    return Ok(());
                }
                Inflight::Probe { log_id_range, inflight_id } => {
                    let (prev, last) = (log_id_range.prev, log_id_range.last);
                    let answer = if holds(&follower, &prev) {
                        // Append the sent entries, and drop the rest of the log after one that differs.
                        let start = prev.next_index() as usize;
                        let end = last.next_index() as usize;
                        let differs = (start..end).any(|i| follower.get(i) != Some(&leader[i]));
                        let rest = if differs { Vec::new() } else { follower.get(end..).unwrap_or(&[]).to_vec() };
                        follower.truncate(start);
                        follower.extend_from_slice(&leader[start..end]);
                        follower.extend(rest);
                        Answer::Ack(last)
                    } else {
                        Answer::Conflict(prev.expect("every log holds the position before it").index)
                    };
                    (inflight_id, answer)
                }
                Inflight::Snapshot { inflight_id } => {
                    prop_assert!(snapshot_len > 0, "a snapshot of nothing for {}", entry);
                    follower = leader[..snapshot_len as usize].to_vec();
                    (inflight_id, Answer::Ack(follower.last().copied()))
                }
                Inflight::None | Inflight::Clear { .. } => {
                    prop_assert!(false, "{} sends {}", entry, inflight);
                    unreachable!()
                }
            };

            // The leader drops the probe and confirms that its stream stopped; the follower got it.
            if *event == 0 && drops < MAX_DROPS && matches!(entry.data.inflight, Inflight::Probe { .. }) {
                drops += 1;
                let clear_id = state.new_inflight_id();
                let clear = entry.data.inflight.into_clear(clear_id).expect("a probe is a log plan");
                entry.data.inflight = clear;
                prop_assert!(entry.data.inflight.cleared(clear_id));
                late.push((inflight_id, answer));
                check_entry(&entry, &leader, &follower)?;
                continue;
            }

            // The answer ends the probe or the snapshot transfer.
            deliver(&mut entry, &config, inflight_id, &answer);
            prop_assert_eq!(&entry.data.inflight, &Inflight::None, "{:?} of {}", answer, inflight_id);

            check_entry(&entry, &leader, &follower)?;
        }
        prop_assert!(false, "no pipeline after {} sends: {}", MAX_SENDS, entry);
    }
}

/// Checks that `entry` is valid, and that its `matching` is at or below the log that the follower
/// shares with the leader.
fn check_entry(entry: &ProgressEntry<C>, leader: &[LogIdOf<C>], follower: &[LogIdOf<C>]) -> Result<(), TestCaseError> {
    let valid = entry.validate();
    prop_assert!(valid.is_ok(), "{}: {:?}", entry, valid);
    let shared = shared_log_id(leader, follower);
    prop_assert!(
        entry.matching() <= shared.as_ref(),
        "{} above the shared {:?}",
        entry,
        shared
    );
    Ok(())
}
