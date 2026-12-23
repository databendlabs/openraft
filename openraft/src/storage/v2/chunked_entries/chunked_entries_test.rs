use std::fmt::Debug;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::ops::RangeInclusive;

use futures_util::Stream;
use futures_util::StreamExt;

use crate::OptionalSend;
use crate::RaftLogReader;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::entry::RaftEntry;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::VoteOf;

const MAX: u64 = u64::MAX;

/// A log of blank entries at `first..=last` that keeps only the default `entries_stream()`, and
/// records the range of each read. `chunked_entries_prop_test` uses it too.
pub(super) struct ChunkLog {
    first: u64,
    last: u64,
    pub(super) reads: Vec<RangeInclusive<u64>>,
    /// Fails the read with this number, counting from 0.
    fail_read: Option<usize>,
    /// Before the read with this number, purges the entries before the given index.
    purge_before_read: Option<(usize, u64)>,
}

impl ChunkLog {
    pub(super) fn new(entries: RangeInclusive<u64>) -> Self {
        Self {
            first: *entries.start(),
            last: *entries.end(),
            reads: vec![],
            fail_read: None,
            purge_before_read: None,
        }
    }

    /// Reads `range` with `entries_stream()`: the index of each entry, or the error message.
    pub(super) fn stream<RB>(&mut self, range: RB) -> Vec<Result<u64, String>>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        UTConfig::<()>::run(async {
            let stream = self.entries_stream(range).await;
            stream.map(|entry| entry.map(|e| e.index()).map_err(|e| e.to_string())).collect().await
        })
    }
}

impl RaftLogReader<UTConfig> for ChunkLog {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<EntryOf<UTConfig>>, io::Error>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        let (Bound::Included(&start), Bound::Included(&end)) = (range.start_bound(), range.end_bound()) else {
            panic!("the default entries_stream() reads inclusive ranges, got: {:?}", range);
        };
        let read = self.reads.len();
        self.reads.push(start..=end);

        if let Some((at, first)) = self.purge_before_read
            && at == read
        {
            self.first = first;
        }
        if self.fail_read == Some(read) {
            return Err(io::Error::other(format!("read {} failed", read)));
        }

        let entries = start.max(self.first)..=end.min(self.last);
        Ok(entries.map(|index| EntryOf::<UTConfig>::new_blank(log_id(1, 1, index))).collect())
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<UTConfig>>, io::Error> {
        Ok(None)
    }
}

fn indexes(range: RangeInclusive<u64>) -> Vec<Result<u64, String>> {
    range.map(Ok).collect()
}

fn nothing() -> Vec<Result<u64, String>> {
    vec![]
}

#[test]
fn test_empty_range_reads_nothing() {
    let mut log = ChunkLog::new(1..=10);

    assert_eq!(nothing(), log.stream(5..5));
    assert_eq!(nothing(), log.stream((Bound::Excluded(MAX), Bound::Unbounded)));
    assert_eq!(nothing(), log.stream(..0));
    assert_eq!(Vec::<RangeInclusive<u64>>::new(), log.reads);
}

#[test]
fn test_short_range_is_one_read() {
    let mut log = ChunkLog::new(1..=100);

    assert_eq!(indexes(3..=6), log.stream(3..7));
    assert_eq!(vec![3..=6], log.reads);
}

#[test]
fn test_chunks_double_up_to_1024_entries() {
    let mut log = ChunkLog::new(1..=4000);

    assert_eq!(indexes(1..=4000), log.stream(1..=4000));
    let want = vec![
        1..=64,
        65..=192,
        193..=448,
        449..=960,
        961..=1984,
        1985..=3008,
        3009..=4000,
    ];
    assert_eq!(want, log.reads);
}

#[test]
fn test_end_of_log_ends_the_stream() {
    tracing::info!("--- a chunk that ends before its last index is the last read");
    {
        let mut log = ChunkLog::new(1..=100);
        assert_eq!(indexes(1..=100), log.stream(1..));
        assert_eq!(vec![1..=64, 65..=192], log.reads);
    }

    tracing::info!("--- an empty chunk after an entry is the last read");
    {
        let mut log = ChunkLog::new(1..=64);
        assert_eq!(indexes(1..=64), log.stream(1..));
        assert_eq!(vec![1..=64, 65..=192], log.reads);
    }
}

#[test]
fn test_purged_start_of_range() {
    tracing::info!("--- the first chunk returns the entries after the purged ones");
    {
        let mut log = ChunkLog::new(31..=100);
        assert_eq!(indexes(31..=100), log.stream(1..=100));
        assert_eq!(vec![1..=64, 65..=100], log.reads);
    }

    tracing::info!("--- an empty first chunk reads the rest of the range in one call");
    {
        let mut log = ChunkLog::new(501..=600);
        assert_eq!(indexes(501..=600), log.stream(1..));
        assert_eq!(vec![1..=64, 1..=MAX], log.reads);
    }
}

#[test]
fn test_range_past_the_last_entry() {
    tracing::info!("--- an empty first chunk short of the range end reads the rest once");
    {
        let mut log = ChunkLog::new(1..=10);
        assert_eq!(nothing(), log.stream(20..=100));
        assert_eq!(vec![20..=83, 20..=100], log.reads);
    }

    tracing::info!("--- an empty first chunk that reaches the range end is the only read");
    {
        let mut log = ChunkLog::new(1..=10);
        assert_eq!(nothing(), log.stream(20..=30));
        assert_eq!(vec![20..=30], log.reads);
    }
}

#[test]
fn test_bounds_at_u64_max() {
    tracing::info!("--- a chunk that would end after u64::MAX ends at it");
    {
        let mut log = ChunkLog::new(MAX - 1..=MAX);
        assert_eq!(indexes(MAX - 1..=MAX), log.stream(MAX - 1..));
        assert_eq!(vec![MAX - 1..=MAX], log.reads);
    }

    tracing::info!("--- a range through u64::MAX");
    {
        let mut log = ChunkLog::new(1..=3);
        assert_eq!(indexes(1..=3), log.stream(..=MAX));
        assert_eq!(vec![0..=63], log.reads);
    }
}

#[test]
fn test_read_error_ends_the_stream() {
    tracing::info!("--- an error in a later chunk follows the entries already read");
    {
        let mut log = ChunkLog::new(1..=200);
        log.fail_read = Some(1);

        let mut want = indexes(1..=64);
        want.push(Err("read 1 failed".to_string()));
        assert_eq!(want, log.stream(1..=200));
        assert_eq!(vec![1..=64, 65..=192], log.reads);
    }

    tracing::info!("--- an error in the first chunk is the only item");
    {
        let mut log = ChunkLog::new(1..=200);
        log.fail_read = Some(0);

        assert_eq!(vec![Err("read 0 failed".to_string())], log.stream(1..=200));
        assert_eq!(vec![1..=64], log.reads);
    }
}

#[test]
fn test_entries_purged_between_chunks_are_an_error() {
    let mut log = ChunkLog::new(1..=200);
    log.purge_before_read = Some((1, 101));

    let mut want = indexes(1..=64);
    want.push(Err(
        "the log changed between two reads: the read of 65..=192 starts at index 101, not at 65".to_string(),
    ));
    assert_eq!(want, log.stream(1..=200));
    assert_eq!(vec![1..=64, 65..=192], log.reads);
}

#[test]
fn test_size_hint() {
    UTConfig::<()>::run(async {
        let mut log = ChunkLog::new(1..=100);

        {
            let mut stream = std::pin::pin!(log.entries_stream(1..=100).await);
            assert_eq!((0, Some(100)), stream.size_hint(), "before a read: the range");

            stream.next().await.unwrap().unwrap();
            assert_eq!(
                (63, Some(99)),
                stream.size_hint(),
                "the first chunk and the unread indexes"
            );

            while stream.next().await.is_some() {}
            assert_eq!((0, Some(0)), stream.size_hint(), "after the end");
        }

        let unbounded = log.entries_stream(0..).await;
        assert_eq!((0, None), unbounded.size_hint(), "more indexes than usize holds");
    })
}
