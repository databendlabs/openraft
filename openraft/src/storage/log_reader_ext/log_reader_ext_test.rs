use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;

use maplit::btreeset;
use openraft_rt_tokio::TokioRuntime;

use super::RaftLogReaderExt;
use super::last_membership_position_in_log;
use crate::Membership;
use crate::OptionalSend;
use crate::RaftLogReader;
use crate::StorageError;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::type_config::alias::VoteOf;

type C = UTConfig<(), TokioRuntime, u64>;

/// A reader that passes each requested range to `BTreeMap::range` unchanged, so it computes no
/// endpoint's successor and reads any index up to `u64::MAX`.
struct MapLogReader {
    entries: BTreeMap<u64, EntryOf<C>>,

    /// The bounds of every range a read asked for, in order.
    reads: Vec<(Bound<u64>, Bound<u64>)>,

    /// When set, every read fails with an I/O error with this message.
    io_error: Option<&'static str>,
}

impl MapLogReader {
    fn new(indexes: impl IntoIterator<Item = u64>) -> Self {
        Self {
            entries: indexes.into_iter().map(|index| (index, entry(index))).collect(),
            reads: vec![],
            io_error: None,
        }
    }

    fn take_reads(&mut self) -> Vec<(Bound<u64>, Bound<u64>)> {
        std::mem::take(&mut self.reads)
    }
}

impl RaftLogReader<C> for MapLogReader {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<EntryOf<C>>, io::Error>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        self.reads.push((range.start_bound().cloned(), range.end_bound().cloned()));

        if let Some(msg) = self.io_error {
            return Err(io::Error::other(msg));
        }

        Ok(self.entries.range(range).map(|(_, entry)| entry.clone()).collect())
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, io::Error> {
        Ok(None)
    }
}

/// The entry stored at `index`; its payload is the index, so every index has a distinct entry.
fn entry(index: u64) -> EntryOf<C> {
    EntryOf::<C>::new_normal(log_id(2, 1, index), index)
}

/// The bounds of a read of only `index`.
fn only(index: u64) -> (Bound<u64>, Bound<u64>) {
    (Bound::Included(index), Bound::Included(index))
}

/// The bounds of a read of `[start, end)`.
fn span(start: u64, end: u64) -> (Bound<u64>, Bound<u64>) {
    (Bound::Included(start), Bound::Excluded(end))
}

/// A membership config whose only voter is `index`, so every index has a distinct config.
fn membership(index: u64) -> Membership<u64, ()> {
    Membership::new_with_defaults(vec![btreeset! {index}], [])
}

#[test]
fn test_lookup_present_and_absent_entries() {
    C::run(async {
        let not_found = |index| StorageError::<C>::read_log_at_index(index, C::err_from_string("log entry not found"));

        tracing::info!("log [0, 3]: indexes 0 and 2 are present, 4 and u64::MAX are absent");
        {
            let mut reader = MapLogReader::new(0..=3);

            for index in [0, 2] {
                assert_eq!(Ok(Some(entry(index))), reader.try_get_log_entry(index).await);
                assert_eq!(vec![only(index)], reader.take_reads(), "index {index}");

                assert_eq!(Ok(log_id(2, 1, index)), reader.get_log_id(index).await);
                assert_eq!(vec![only(index)], reader.take_reads(), "index {index}");
            }

            for index in [4, u64::MAX] {
                assert_eq!(Ok(None), reader.try_get_log_entry(index).await);
                assert_eq!(vec![only(index)], reader.take_reads(), "index {index}");

                assert_eq!(Err(not_found(index)), reader.get_log_id(index).await);
                assert_eq!(vec![only(index)], reader.take_reads(), "index {index}");
            }
        }

        tracing::info!("log [u64::MAX - 1, u64::MAX]: index u64::MAX is present, 0 and 2 are absent");
        {
            let mut reader = MapLogReader::new([u64::MAX - 1, u64::MAX]);

            let index = u64::MAX;
            assert_eq!(Ok(Some(entry(index))), reader.try_get_log_entry(index).await);
            assert_eq!(vec![only(index)], reader.take_reads());

            assert_eq!(Ok(log_id(2, 1, index)), reader.get_log_id(index).await);
            assert_eq!(vec![only(index)], reader.take_reads());

            for index in [0, 2] {
                assert_eq!(Ok(None), reader.try_get_log_entry(index).await);
                assert_eq!(vec![only(index)], reader.take_reads(), "index {index}");

                assert_eq!(Err(not_found(index)), reader.get_log_id(index).await);
                assert_eq!(vec![only(index)], reader.take_reads(), "index {index}");
            }
        }
    });
}

#[test]
fn test_lookup_io_error_reads_logs() {
    C::run(async {
        tracing::info!("every read of log [0, 3] fails: both lookups report reading logs");
        {
            let mut reader = MapLogReader::new(0..=3);
            reader.io_error = Some("disk failed");

            let want = StorageError::<C>::read_logs(C::err_from_error(&io::Error::other("disk failed")));

            for index in [2, u64::MAX] {
                assert_eq!(Err(want.clone()), reader.try_get_log_entry(index).await);
                assert_eq!(vec![only(index)], reader.take_reads(), "index {index}");

                assert_eq!(Err(want.clone()), reader.get_log_id(index).await);
                assert_eq!(vec![only(index)], reader.take_reads(), "index {index}");
            }
        }
    });
}

#[test]
fn test_last_membership_in_log_reads_backward_64_at_a_time() {
    C::run(async {
        let mut reader = MapLogReader::new(0..=100);
        for index in [2, 90] {
            let mut entry = EntryOf::<C>::new_membership(log_id(2, 1, index), membership(index));
            entry.timestamp = 1_000 + index;
            reader.entries.insert(index, entry);
        }
        let found = |index| {
            Some(StoredMembershipOf::<C>::new(
                Some(log_id(2, 1, index)),
                membership(index),
            ))
        };

        tracing::info!("log [0, 100], membership entries at 2 and 90: the first read finds 90");
        {
            let position = last_membership_position_in_log(&mut reader, 0..101).await.unwrap().unwrap();
            assert_eq!(log_id(2, 1, 90), position.log_id);
            assert_eq!(1_090, position.timestamp);
            assert_eq!(membership(90), position.payload);
            assert_eq!(vec![span(37, 101)], reader.take_reads());
        }

        tracing::info!("search again before 90: the second read finds 2");
        {
            assert_eq!(Ok(found(2)), reader.last_membership_in_log(0..90).await);
            assert_eq!(vec![span(26, 90), span(0, 26)], reader.take_reads());
        }

        tracing::info!("a range without a membership entry is read as given, past the last entry too");
        {
            assert_eq!(Ok(None), reader.last_membership_in_log(91..200).await);
            assert_eq!(vec![span(136, 200), span(91, 136)], reader.take_reads());

            assert_eq!(Ok(None), reader.last_membership_in_log(5..5).await);
            assert!(reader.take_reads().is_empty(), "an empty range reads nothing");
        }

        tracing::info!("every read fails: the search reports reading logs");
        {
            reader.io_error = Some("disk failed");

            let want = StorageError::<C>::read_logs(C::err_from_error(&io::Error::other("disk failed")));
            assert_eq!(Err(want), reader.last_membership_in_log(0..101).await);
            assert_eq!(vec![span(37, 101)], reader.take_reads());
        }
    });
}
