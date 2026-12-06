//! A log store that records when each append is submitted, for the write trace.

use std::io;

use openraft::LogState;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::alias::LogIdOf;
use openraft::alias::VoteOf;
use openraft::entry::RaftEntry;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;

use crate::write_trace;

/// Record an `append` step, with the indexes of its entries, whenever RaftCore submits an append
/// to `inner`, then pass the append on unchanged.
///
/// Recording happens in the call itself, so it adds no task switch; with the write trace off, the
/// entries are passed on without being collected first.
pub(crate) struct TracedLog<L> {
    inner: L,
}

impl<L> TracedLog<L> {
    pub(crate) fn new(inner: L) -> Self {
        Self { inner }
    }
}

impl<C, L> RaftLogStorage<C> for TracedLog<L>
where
    C: RaftTypeConfig,
    L: RaftLogStorage<C>,
{
    type LogReader = L::LogReader;

    async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error> {
        self.inner.get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.inner.get_log_reader().await
    }

    async fn save_vote(&mut self, vote: &VoteOf<C>) -> Result<(), io::Error> {
        self.inner.save_vote(vote).await
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        self.inner.save_committed(committed).await
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<C>>, io::Error> {
        self.inner.read_committed().await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = C::Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        if !write_trace::enabled() {
            return self.inner.append(entries, callback).await;
        }

        let entries = entries.into_iter().collect::<Vec<_>>();
        if let (Some(first), Some(last)) = (entries.first(), entries.last()) {
            write_trace::mark("append", first.log_id().index(), last.log_id().index());
        }
        self.inner.append(entries, callback).await
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        self.inner.truncate_after(last_log_id).await
    }

    async fn purge(&mut self, log_id: LogIdOf<C>) -> Result<(), io::Error> {
        self.inner.purge(log_id).await
    }
}
