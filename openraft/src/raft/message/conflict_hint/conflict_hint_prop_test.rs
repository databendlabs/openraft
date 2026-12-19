//! A property test of conflict hints: a follower samples its log with
//! `FollowingHandler::conflict_hint()`, and the leader compares the samples with its own log with
//! [`ConflictHint::compare()`].
//!
//! The leader lowers the search range of the follower to the divergence index of the comparison,
//! and probes after the shared log ID. A divergence at or below the last index that the two logs
//! share makes the leader search below the matching point, and can make it send a snapshot that
//! the follower does not need. The test builds a leader log of leader runs and a follower log
//! that shares a prefix of it, may continue the run of the last shared leader past where the
//! leader log ends that run, and then holds entries of other leaders. The follower has a committed
//! index and a purge boundary, and the leader a purge boundary.

use std::time::Duration;

use proptest::collection::vec;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::proptest;
use proptest::strategy::Strategy;

use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::raft::ConflictHint;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::VoteOf;

type C = UTConfig;

/// The most leader run ends that a hint holds after the committed log ID: one less than
/// `MAX_CONFLICT_HINT_LOG_IDS`, which counts the committed log ID too.
const MAX_RUN_ENDS: usize = 7;

#[derive(Debug, Clone)]
struct Case {
    /// The entry count of each leader of the leader log, in log order.
    leader_runs: Vec<u64>,
    /// How many leading entries of the leader log the follower holds.
    shared: usize,
    /// How many more entries of the leader of the last shared entry the follower holds, as when a
    /// later leader overwrote the uncommitted end of that leader's run.
    extended: u64,
    /// The entry count of each leader of the follower log after those. These leaders are not in the
    /// leader log.
    follower_runs: Vec<u64>,
    /// How many leading entries of the follower log are committed, and how many of them purged.
    follower_committed: usize,
    follower_purged: usize,
    /// How many leading entries of the leader log are purged.
    leader_purged: usize,
}

fn case() -> impl Strategy<Value = Case> {
    let shape = (vec(1u64..=4, 1..=6), 0u64..=3, vec(1u64..=3, 0..=5));
    shape.prop_flat_map(|(leader_runs, extended, follower_runs)| {
        let leader_len = leader_runs.iter().sum::<u64>() as usize;
        (0..=leader_len, 0..=leader_len).prop_flat_map(move |(shared, leader_purged)| {
            let (leader_runs, follower_runs) = (leader_runs.clone(), follower_runs.clone());
            (0..=shared).prop_flat_map(move |follower_committed| {
                let (leader_runs, follower_runs) = (leader_runs.clone(), follower_runs.clone());
                (0..=follower_committed).prop_map(move |follower_purged| Case {
                    leader_runs: leader_runs.clone(),
                    shared,
                    extended,
                    follower_runs: follower_runs.clone(),
                    follower_committed,
                    follower_purged,
                    leader_purged,
                })
            })
        })
    })
}

/// Returns the log ID of every entry of the leader log, and of the follower log.
///
/// Leader run `i` has term `i + 1` and node 1. The follower continues the leader of its last
/// shared entry, and its own runs are of node 2, from the term of that leader on, so they are
/// greater than every leader before them.
fn logs(case: &Case) -> (Vec<LogIdOf<C>>, Vec<LogIdOf<C>>) {
    let mut leader = Vec::new();
    for (i, len) in case.leader_runs.iter().enumerate() {
        for _ in 0..*len {
            leader.push(log_id(i as u64 + 1, 1, leader.len() as u64));
        }
    }

    let mut follower = leader[..case.shared].to_vec();
    if let Some(last) = follower.last().copied() {
        for _ in 0..case.extended {
            let index = follower.len() as u64;
            follower.push(log_id(last.leader_id.term, last.leader_id.node_id, index));
        }
    }
    let first_term = follower.last().map_or(1, |last| last.leader_id.term);
    for (i, len) in case.follower_runs.iter().enumerate() {
        for _ in 0..*len {
            follower.push(log_id(first_term + i as u64, 2, follower.len() as u64));
        }
    }
    (leader, follower)
}

/// Returns a `LogIdList` of `log` with its first `purged` entries purged.
fn list(log: &[LogIdOf<C>], purged: usize) -> LogIdList<<C as crate::RaftTypeConfig>::LeaderId> {
    let mut list = LogIdList::default();
    list.extend(log.iter().copied());
    if let Some(boundary) = purged.checked_sub(1).map(|last| log[last]) {
        list.purge(&boundary);
    }
    list
}

/// Returns the hint that the follower of `case` builds from its log.
fn follower_hint(case: &Case, follower: &[LogIdOf<C>]) -> ConflictHint<C> {
    let mut eng = Engine::<C>::testing_default(0);
    eng.state.enable_validation(false);
    let vote = VoteOf::<C>::new_committed(100, 1);
    eng.state.vote.update(C::now(), Duration::from_millis(500), vote);

    eng.state.log_ids = list(follower, case.follower_purged);
    let committed = case.follower_committed.checked_sub(1).map(|last| follower[last]);
    eng.state.update_local_committed(&committed);

    eng.following_handler().conflict_hint()
}

/// Returns the last log ID of each leader run of `log`.
fn run_ends(log: &[LogIdOf<C>]) -> Vec<LogIdOf<C>> {
    let ends = log.windows(2).filter(|w| w[0].leader_id != w[1].leader_id).map(|w| w[0]);
    ends.chain(log.last().copied()).collect()
}

proptest! {
    /// The hint holds the committed log ID when the follower knows one, then the ends of the
    /// follower's leader runs after it, at most `MAX_RUN_ENDS` of them, the most recent ones. Its
    /// last sample is the tail of the follower log.
    #[test]
    fn prop_hint_samples_the_follower_log(case in case()) {
        let (_, follower) = logs(&case);
        let hint = follower_hint(&case, &follower);

        let committed = case.follower_committed.checked_sub(1).map(|last| follower[last]);
        // The purged entries precede the committed one, so no purged run end is sampled.
        let later_ends = run_ends(&follower)
            .into_iter()
            .filter(|end| Some(end.index) > committed.map(|c| c.index));
        let later_ends = later_ends.collect::<Vec<_>>();
        let recent = later_ends.len().saturating_sub(MAX_RUN_ENDS);
        let want = committed.into_iter().chain(later_ends[recent..].iter().copied()).collect::<Vec<_>>();
        prop_assert_eq!(&hint.log_ids, &want);

        // The tail is the last entry, which is the purge boundary of a fully purged log.
        prop_assert_eq!(hint.log_ids.last(), follower.last());
    }

    /// The comparison returns a log ID that both logs hold, and a divergence index after every
    /// index they share, so the leader never searches below the matching point. Both are those
    /// that `compare()` documents: the greatest log ID of a sampled leader at or before its sample
    /// in the leader log, and the first index that the samples prove different.
    #[test]
    fn prop_compare_finds_a_shared_log_id_and_no_early_divergence(case in case()) {
        let (leader, follower) = logs(&case);
        let hint = follower_hint(&case, &follower);
        let (common, divergence) = hint.compare(&list(&leader, case.leader_purged));

        // The logs share their first `shared_len` entries.
        let shared_len = leader.iter().zip(&follower).take_while(|(l, f)| l == f).count();
        if let Some(common) = common {
            let index = common.index as usize;
            prop_assert!(index < shared_len, "{} is not shared: {} entries are", common, shared_len);
            prop_assert_eq!(leader[index], common);
            prop_assert_eq!(follower[index], common);
        }
        prop_assert!(divergence >= shared_len as u64, "divergence {} below shared {}", divergence, shared_len);

        // The leader log holds the log IDs from its purge boundary on.
        let first = case.leader_purged.saturating_sub(1);
        let held = |index: u64| (first..leader.len()).contains(&(index as usize));

        let mut want_common = None;
        let mut want_divergence = hint.log_ids.last().map_or(0, |last| last.index + 1);
        for sample in &hint.log_ids {
            let same_leader = (first..leader.len())
                .rev()
                .map(|index| leader[index])
                .find(|id| id.leader_id == sample.leader_id && id.index <= sample.index);
            if let Some(shared) = same_leader {
                if shared.index < sample.index {
                    want_divergence = want_divergence.min(shared.index + 1);
                }
                want_common = want_common.max(Some(shared));
            }
            if held(sample.index) && leader[sample.index as usize] != *sample {
                want_divergence = want_divergence.min(sample.index);
            }
        }
        prop_assert_eq!(common, want_common);
        prop_assert_eq!(divergence, want_divergence);
    }
}
