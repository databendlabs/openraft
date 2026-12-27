use std::fmt::Debug;
use std::io;
use std::ops::RangeBounds;
use std::ops::RangeInclusive;
use std::sync::Arc;

use futures_util::Stream;
use futures_util::StreamExt;
use futures_util::stream;
use openraft_macros::since;

use super::LogTailCacheStats;
use super::Tail;
use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::storage::LeaderBoundedStreamResult;
use crate::storage::RaftLogReader;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LeaderIdOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::VoteOf;

/// A reader returned by [`LogTailCache`](super::LogTailCache).
#[since(version = "0.10.3")]
#[derive(Debug)]
pub struct LogTailCacheReader<C, R>
where C: RaftTypeConfig
{
    pub(super) inner: R,
    pub(super) tail: Option<Arc<Tail<C>>>,
}

impl<C, R> LogTailCacheReader<C, R>
where C: RaftTypeConfig
{
    /// Read counters shared by the store and all its readers, or `None` if caching is disabled.
    #[since(version = "0.10.3")]
    pub fn stats(&self) -> Option<LogTailCacheStats> {
        self.tail.as_ref().map(|tail| tail.stats())
    }
}

impl<C, R> RaftLogReader<C> for LogTailCacheReader<C, R>
where
    C: RaftTypeConfig,
    R: RaftLogReader<C>,
    EntryOf<C>: Clone,
{
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> io::Result<Vec<EntryOf<C>>>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        if let Some(tail) = &self.tail {
            let entries = tail.get(&range);
            tail.try_get.record(entries.is_some());
            if let Some(entries) = entries {
                return Ok(entries);
            }
        }
        self.inner.try_get_log_entries(range).await
    }

    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> io::Result<Vec<EntryOf<C>>> {
        if let Some(tail) = &self.tail {
            let entries = tail.get(&(start..end));
            tail.limited_get.record(entries.is_some());
            if let Some(entries) = entries {
                return Ok(entries);
            }
        }
        self.inner.limited_get_log_entries(start, end).await
    }

    async fn entries_stream<RB>(&mut self, range: RB) -> impl Stream<Item = io::Result<EntryOf<C>>> + OptionalSend
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        if let Some(entries) = self.tail.as_ref().and_then(|tail| tail.get(&range)) {
            return stream::iter(entries.into_iter().map(Ok)).left_stream();
        }
        self.inner.entries_stream(range).await.right_stream()
    }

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

    async fn read_vote(&mut self) -> io::Result<Option<VoteOf<C>>> {
        self.inner.read_vote().await
    }

    async fn get_key_log_ids(&mut self, range: RangeInclusive<LogIdOf<C>>) -> io::Result<Vec<LogIdOf<C>>> {
        self.inner.get_key_log_ids(range).await
    }
}
