//! A log reader that records each read of log replication, for the write trace.

use std::fmt::Debug;
use std::io;
use std::ops::RangeBounds;
use std::ops::RangeInclusive;

use futures::Stream;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::RaftTypeConfig;
use openraft::alias::EntryOf;
use openraft::alias::LeaderIdOf;
use openraft::alias::LogIdOf;
use openraft::alias::VoteOf;
use openraft::storage::LeaderBoundedStreamResult;

use crate::write_trace;

/// Record a `replication_read` step, with the indexes of the entries read, for every
/// `limited_get_log_entries()` call, through which a replication task reads the entries of its
/// next AppendEntries request.
///
/// Every method passes the call on to `inner`, so that the reads run the same code as without
/// the wrapper, including the methods `inner` overrides. The state machine worker reads through
/// `try_get_log_entries()`, which records nothing.
pub(crate) struct TracedReader<R> {
    inner: R,
}

impl<R> TracedReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self { inner }
    }
}

impl<C, R> RaftLogReader<C> for TracedReader<R>
where
    C: RaftTypeConfig,
    R: RaftLogReader<C>,
{
    async fn leader_bounded_stream<RB>(
        &mut self,
        leader: LeaderIdOf<C>,
        range: RB,
    ) -> impl Stream<Item = LeaderBoundedStreamResult<C>> + OptionalSend
    where
        RB: RangeBounds<u64> + Clone + Debug + OptionalSend,
    {
        self.inner.leader_bounded_stream(leader, range).await
    }

    async fn entries_stream<RB>(
        &mut self,
        range: RB,
    ) -> impl Stream<Item = Result<EntryOf<C>, io::Error>> + OptionalSend
    where
        RB: RangeBounds<u64> + Clone + Debug + OptionalSend,
    {
        self.inner.entries_stream(range).await
    }

    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<EntryOf<C>>, io::Error> {
        self.inner.try_get_log_entries(range).await
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, io::Error> {
        self.inner.read_vote().await
    }

    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> Result<Vec<EntryOf<C>>, io::Error> {
        let begun = write_trace::now();
        let entries = self.inner.limited_get_log_entries(start, end).await?;
        if let Some((first, last)) = write_trace::indexes(&entries) {
            write_trace::span("replication_read", first, last, None, begun);
        }
        Ok(entries)
    }

    async fn get_key_log_ids(&mut self, range: RangeInclusive<LogIdOf<C>>) -> Result<Vec<LogIdOf<C>>, io::Error> {
        self.inner.get_key_log_ids(range).await
    }
}

#[cfg(test)]
mod tests {
    use log_mem::LogStore;
    use openraft::RaftLogReader;
    use openraft::entry::RaftEntry;
    use openraft::storage::RaftLogStorage;
    use openraft::storage::RaftLogStorageExt;
    use openraft::testing::blank_ent;
    use raft_kv_log_wal_sm_mem::TypeConfig;

    use super::*;

    #[tokio::test]
    async fn a_replication_read_is_recorded_and_an_apply_read_is_not() -> io::Result<()> {
        write_trace::enable(write_trace::DEFAULT_WRITES);
        let mut store = LogStore::<TypeConfig>::default();
        let entries = (31..=33).map(|index| blank_ent::<TypeConfig>(1, 1, index));
        store.blocking_append(entries).await.map_err(io::Error::other)?;
        let mut reader = TracedReader::new(store.get_log_reader().await);

        let replicated = reader.limited_get_log_entries(31, 34).await?;
        let applied = reader.try_get_log_entries(31..34).await?;
        let log_ids = |entries: &[EntryOf<TypeConfig>]| entries.iter().map(|entry| entry.log_id()).collect::<Vec<_>>();
        assert_eq!(log_ids(&replicated), log_ids(&applied));

        let report = write_trace::report();
        let steps = report["steps"].as_array().unwrap();
        let reads = steps.iter().filter(|step| step["step"] == "replication_read" && step["first"] == 31);
        let reads = reads.collect::<Vec<_>>();
        assert_eq!(1, reads.len(), "only the replication read is recorded");
        assert_eq!(33, reads[0]["last"]);
        Ok(())
    }
}
