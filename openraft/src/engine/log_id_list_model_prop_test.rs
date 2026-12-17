//! A property test of [`LogIdList`]'s appends, truncations and purges against a model that keeps
//! every log ID.

use proptest::arbitrary::any;
use proptest::collection;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::sample::Index;
use proptest::strategy::Just;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;

use crate::LogId;
use crate::engine::LogIdList;
use crate::engine::testing::UtClid;
use crate::engine::testing::log_id;

/// Returns the log ID at `index` of the leader of `rank`.
///
/// The leader of rank `r` has term `r / 3 + 1` and node ID `r % 3 + 1`, so a greater rank is a
/// greater leader, and leaders of one term differ only by node ID.
fn ranked_log_id(rank: u64, index: u64) -> LogId<UtClid> {
    log_id(rank / 3 + 1, rank % 3 + 1, index)
}

/// Returns the rank of the leader of `id`, the inverse of [`ranked_log_id()`].
fn rank_of(id: &LogId<UtClid>) -> u64 {
    let leader = id.committed_leader_id();
    (leader.term - 1) * 3 + (leader.node_id - 1)
}

/// The `LogIdList` method an append goes through.
#[derive(Debug, Clone, Copy)]
enum Via {
    Append,
    Extend,
    ExtendFromSameLeader,
}

/// One change to the log.
///
/// The positions are chosen against the model when the action runs, so an action stays valid when
/// shrinking removes the actions before it.
#[derive(Debug, Clone)]
enum Action {
    /// Append `len` log IDs after the last one, of its leader or of a leader `bump` ranks above it.
    Append { bump: u64, len: u64, via: Via },
    /// Delete the log IDs from a position in the retained log IDs, or past their end.
    Truncate { at: Index },
    /// Purge up to the purge boundary or a retained log ID.
    Purge { upto: Index },
}

fn action_strategy() -> impl Strategy<Value = Action> {
    let via = prop_oneof![Just(Via::Append), Just(Via::Extend), Just(Via::ExtendFromSameLeader)];
    prop_oneof![
        3 => (0u64..=2, 1u64..=3, via).prop_map(|(bump, len, via)| Action::Append { bump, len, via }),
        1 => any::<Index>().prop_map(|at| Action::Truncate { at }),
        1 => any::<Index>().prop_map(|upto| Action::Purge { upto }),
    ]
}

/// Every log ID that a `LogIdList` knows: the purge boundary and the retained log IDs.
#[derive(Default)]
struct Model {
    purged: Option<LogId<UtClid>>,

    /// The retained log IDs, at consecutive indexes from the one after `purged`, or from 0.
    logs: Vec<LogId<UtClid>>,

    /// The greatest rank appended so far, so the checks also query leaders whose log IDs are gone.
    max_rank: u64,
}

impl Model {
    fn first_index(&self) -> u64 {
        self.purged.map_or(0, |purged| purged.index() + 1)
    }

    fn next_index(&self) -> u64 {
        self.first_index() + self.logs.len() as u64
    }

    fn last(&self) -> Option<&LogId<UtClid>> {
        self.logs.last().or(self.purged.as_ref())
    }

    fn get(&self, index: u64) -> Option<LogId<UtClid>> {
        if self.purged.is_some_and(|purged| purged.index() == index) {
            return self.purged;
        }
        let position = index.checked_sub(self.first_index())?;
        self.logs.get(position as usize).copied()
    }

    /// Returns the greatest known log ID of `leader` at or before `index`. Of the purged log IDs,
    /// only the purge boundary is known.
    fn get_at_or_before(&self, leader: &UtClid, index: u64) -> Option<LogId<UtClid>> {
        let mut known = self.purged.iter().chain(self.logs.iter());
        known.rfind(|id| id.committed_leader_id() == leader && id.index() <= index).copied()
    }

    /// Returns the last retained log ID of each run of one leader, in log order.
    fn key_log_ids(&self) -> Vec<LogId<UtClid>> {
        let mut keys = Vec::new();
        for (i, id) in self.logs.iter().enumerate() {
            let next = self.logs.get(i + 1);
            if next.is_none_or(|next| next.committed_leader_id() != id.committed_leader_id()) {
                keys.push(*id);
            }
        }
        keys
    }

    /// Applies `action` to `list` and to this model.
    fn apply(&mut self, list: &mut LogIdList<UtClid>, action: &Action) {
        match *action {
            Action::Append { bump, len, via } => {
                let rank = self.last().map_or(0, rank_of) + bump;
                let first = self.next_index();
                let ids = (first..first + len).map(|index| ranked_log_id(rank, index)).collect::<Vec<_>>();
                match via {
                    Via::Append => ids.iter().for_each(|id| list.append(*id)),
                    Via::Extend => list.extend(ids.iter().copied()),
                    Via::ExtendFromSameLeader => list.extend_from_same_leader(ids.iter().copied()),
                }
                self.logs.extend(ids);
                self.max_rank = self.max_rank.max(rank);
            }
            Action::Truncate { at } => {
                // Keep 0 to all of the retained log IDs, or truncate one past their end.
                let kept = at.index(self.logs.len() + 2);
                list.truncate(self.first_index() + kept as u64);
                self.logs.truncate(kept);
            }
            Action::Purge { upto } => {
                let known = self.purged.iter().chain(self.logs.iter()).copied().collect::<Vec<_>>();
                if known.is_empty() {
                    return;
                }
                let target = known[upto.index(known.len())];
                list.purge(&target);

                // Purging up to the purge boundary again changes nothing.
                if self.purged != Some(target) {
                    let purged = (target.index() - self.first_index()) as usize;
                    self.logs.drain(..=purged);
                    self.purged = Some(target);
                }
            }
        }
    }
}

/// Compares each query of `list` with `model`, for every index up to two past the last log ID and
/// every leader up to one rank above the greatest appended.
fn check(list: &LogIdList<UtClid>, model: &Model) -> Result<(), TestCaseError> {
    prop_assert_eq!(list.purged(), model.purged.as_ref(), "purged()");
    prop_assert_eq!(list.last(), model.last(), "last()");
    let first = list.first().map(|id| id.into_log_id());
    prop_assert_eq!(first, model.logs.first().copied(), "first()");
    let key_log_ids = model.key_log_ids();
    prop_assert_eq!(list.key_log_ids(), key_log_ids.as_slice(), "key_log_ids()");

    for index in 0..model.next_index() + 2 {
        prop_assert_eq!(list.get(index), model.get(index), "get({})", index);

        for rank in 0..=model.max_rank + 1 {
            let leader = *ranked_log_id(rank, 0).committed_leader_id();
            let got = list.get_at_or_before(&leader, index);
            let want = model.get_at_or_before(&leader, index);
            prop_assert_eq!(got, want, "get_at_or_before({}, {})", leader, index);
        }
    }
    Ok(())
}

proptest! {
    /// After each append, truncation and purge, every query of `LogIdList` returns what a model
    /// that keeps every log ID returns.
    #[test]
    fn prop_log_id_list_matches_model(actions in collection::vec(action_strategy(), 1..=24)) {
        let mut list = LogIdList::<UtClid>::default();
        let mut model = Model::default();

        for (step, action) in actions.iter().enumerate() {
            model.apply(&mut list, action);
            check(&list, &model).map_err(|e| TestCaseError::fail(format!("after step {step}, {action:?}: {e}")))?;
        }
    }
}
