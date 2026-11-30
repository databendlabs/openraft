use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;

use super::RaftLogReaderExt;
use crate::OptionalSend;
use crate::RaftLogReader;
use crate::StorageError;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::entry::RaftEntry;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::VoteOf;

type C = UTConfig;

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
