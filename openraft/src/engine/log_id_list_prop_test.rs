//! A property test of [`LogIdList::get_key_log_ids()`] against a linear scan of the same log.

use std::ops::RangeInclusive;

use proptest::collection;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::strategy::Just;
use proptest::strategy::Strategy;

use crate::engine::LogIdList;
use crate::engine::log_id_list_test::MockLogReader;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::LogIdOf;

/// Where a generated log sits in the `u64` index space.
#[derive(Debug, Clone)]
enum Placement {
    /// The first entry is at this index.
    From(u64),
    /// The last entry is this many indexes below `u64::MAX`.
    BelowMax(u64),
}

/// A log of consecutive entries in runs of one leader each, and the range of it to load.
#[derive(Debug, Clone)]
struct Case {
    /// The number of entries of each leader, in log order. The leader of run `i` has term `i + 1`.
    run_lens: Vec<usize>,
    placement: Placement,
    /// The positions in the log of the first and the last entry to load.
    range: RangeInclusive<usize>,
}

impl Case {
    fn first_index(&self) -> u64 {
        let len = self.run_lens.iter().sum::<usize>() as u64;
        match self.placement {
            Placement::From(index) => index,
            Placement::BelowMax(gap) => u64::MAX - gap - (len - 1),
        }
    }

    /// Returns the log ID of every entry, in index order.
    fn log(&self) -> Vec<LogIdOf<UTConfig>> {
        let first_index = self.first_index();
        let mut log = Vec::new();
        for (i, len) in self.run_lens.iter().enumerate() {
            let term = i as u64 + 1;
            for _ in 0..*len {
                // Add the position instead of counting up: the last entry can be at `u64::MAX`.
                let index = first_index + log.len() as u64;
                log.push(log_id(term, 1, index));
            }
        }
        log
    }
}

/// Generates 1 to 8 leader runs of 1 to 16 entries, at low indexes or ending at or just below
/// `u64::MAX`, and the range that is left after skipping up to 16 entries from each end.
fn case_strategy() -> impl Strategy<Value = Case> {
    let skips = (0usize..=16, 0usize..=16);
    let run_lens = collection::vec(1usize..=16, 1..=8);
    let placement = prop_oneof![
        (0u64..=4).prop_map(Placement::From),
        Just(Placement::BelowMax(0)),
        (1u64..=4).prop_map(Placement::BelowMax),
    ];

    // The skips come first, so they shrink first: the range widens toward the whole log before the
    // runs shrink.
    (skips, run_lens, placement).prop_map(|((skip_front, skip_back), run_lens, placement)| {
        let last = run_lens.iter().sum::<usize>() - 1;
        let start = skip_front.min(last);
        let end = last.saturating_sub(skip_back).max(start);
        Case {
            run_lens,
            placement,
            range: start..=end,
        }
    })
}

/// Returns the last log ID of each run of one leader in `log`, in log order.
fn last_of_each_run(log: &[LogIdOf<UTConfig>]) -> Vec<LogIdOf<UTConfig>> {
    let mut lasts = Vec::new();
    for (i, id) in log.iter().enumerate() {
        let next = log.get(i + 1);
        let run_ends = next.is_none_or(|next| next.committed_leader_id() != id.committed_leader_id());
        if run_ends {
            lasts.push(*id);
        }
    }
    lasts
}

proptest! {
    /// `get_key_log_ids()` returns the last log ID of each leader run in the range, as a linear
    /// scan of the log does, and reads no entry outside the range.
    #[test]
    fn prop_get_key_log_ids_matches_linear_scan(case in case_strategy()) {
        let log = case.log();
        let loaded = &log[case.range.clone()];
        let want = last_of_each_run(loaded);

        let first = loaded[0];
        let last = loaded[loaded.len() - 1];
        let mut reader = MockLogReader::new(log);
        let got = UTConfig::<()>::run(LogIdList::get_key_log_ids(first..=last, &mut reader));

        prop_assert_eq!(got.map_err(|e| e.to_string()), Ok(want));

        let indexes = first.index()..=last.index();
        let outside = reader.reads.iter().copied().filter(|i| !indexes.contains(i)).collect::<Vec<_>>();
        prop_assert!(outside.is_empty(), "reads outside {:?}: {:?}", indexes, outside);
    }
}
