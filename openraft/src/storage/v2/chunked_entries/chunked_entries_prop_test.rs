//! A property test of the default [`entries_stream()`](crate::RaftLogReader::entries_stream), which
//! reads a range in chunks, against the entries that the log stores.

use std::ops::Bound;
use std::ops::RangeBounds;
use std::ops::RangeInclusive;

use proptest::bool;
use proptest::option;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::sample::select;
use proptest::strategy::Just;
use proptest::strategy::Strategy;

use super::chunked_entries_test::ChunkLog;

/// The offsets from the first index of a range at which its first five reads end, as
/// `test_chunks_double_up_to_1024_entries` checks.
const READ_ENDS: [u64; 5] = [63, 191, 447, 959, 1983];

/// How a bound of the range is given.
#[derive(Debug, Clone, Copy)]
enum Edge {
    Included,
    Excluded,
    Unbounded,
}

impl Edge {
    fn bound(self, index: u64) -> Bound<u64> {
        match self {
            Self::Included => Bound::Included(index),
            Self::Excluded => Bound::Excluded(index),
            Self::Unbounded => Bound::Unbounded,
        }
    }
}

/// A log of blank entries, and a range of indexes to stream from it.
#[derive(Debug)]
struct Case {
    /// The indexes of the stored entries; none when the start is greater than the end.
    stored: RangeInclusive<u64>,
    range: (Bound<u64>, Bound<u64>),
}

/// An offset from the first index of a range: a small one, one within its first four reads, or
/// one next to the end of one of its first five reads.
fn offset_strategy() -> impl Strategy<Value = u64> {
    prop_oneof![
        0u64..=3,
        0u64..=1000,
        (select(READ_ENDS.to_vec()), 0u64..=2).prop_map(|(end, d)| end - 1 + d),
    ]
}

/// Returns the index `offset` before or after `index`, stopping at 0 and `u64::MAX`.
fn shift(index: u64, (before, offset): (bool, u64)) -> u64 {
    if before {
        index.saturating_sub(offset)
    } else {
        index.saturating_add(offset)
    }
}

/// Generates a range that starts near index 0 or near `u64::MAX`, and a log whose two ends are
/// each before or after the range's first index, or an empty log.
fn case_strategy() -> impl Strategy<Value = Case> {
    let first = prop_oneof![0u64..=3, Just(u64::MAX - 2000), (u64::MAX - 70)..=u64::MAX];
    let edge = || prop_oneof![Just(Edge::Included), Just(Edge::Excluded), Just(Edge::Unbounded)];
    let range = (first, edge(), edge(), offset_strategy());
    let end = || (bool::weighted(0.3), offset_strategy());
    let stored = option::weighted(0.9, (end(), end()));

    (range, stored).prop_map(|((first, start, end, len), stored)| {
        let stored = match stored {
            Some((a, b)) => {
                let (a, b) = (shift(first, a), shift(first, b));
                a.min(b)..=a.max(b)
            }
            // An empty log: no index lies in a range whose start is greater than its end.
            None => RangeInclusive::new(1, 0),
        };
        Case {
            stored,
            range: (start.bound(first), end.bound(first.saturating_add(len))),
        }
    })
}

/// Returns whether `range` holds every index of `read`.
fn holds(range: &(Bound<u64>, Bound<u64>), read: &RangeInclusive<u64>) -> bool {
    range.contains(read.start()) && range.contains(read.end())
}

proptest! {
    /// The default `entries_stream()` yields each stored entry in the range once, in index order,
    /// and reads no index outside the range.
    #[test]
    fn prop_entries_stream_yields_stored_entries_in_range(case in case_strategy()) {
        let in_range = case.stored.clone().filter(|index| case.range.contains(index));
        let want = in_range.map(Ok).collect::<Vec<Result<u64, String>>>();

        let mut log = ChunkLog::new(case.stored.clone());
        let got = log.stream(case.range);
        prop_assert_eq!(got, want);

        let outside = log.reads.iter().filter(|read| !holds(&case.range, read)).collect::<Vec<_>>();
        prop_assert!(outside.is_empty(), "reads outside {:?}: {:?}", case.range, outside);
    }
}
