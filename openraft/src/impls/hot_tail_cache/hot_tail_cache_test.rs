use std::fmt::Debug;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::pin::pin;

use futures_util::FutureExt;
use futures_util::TryStreamExt;
use futures_util::poll;
use tokio::sync::oneshot;

use super::HotTailCache;
use crate::OptionalSend;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::storage::IOFlushed;
use crate::storage::LogState;
use crate::storage::RaftLogReader;
use crate::storage::RaftLogStorage;
use crate::storage::testing::MemLog;
use crate::testing::blank_ent;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::VoteOf;

type C = UTConfig;

#[test]
fn serves_the_shared_tail_and_forwards_incomplete_ranges() {
    C::run(async {
        let mut store = HotTailCache::new(GatedLog::default(), 3);
        let mut apply = store.get_log_reader().await;
        let mut replication = store.get_log_reader().await;

        tracing::info!(
            first = 1,
            last = 6,
            capacity = 3,
            "append more entries than fit in the cache"
        );
        {
            let entries = (1..=6).map(|index| blank_ent::<C>(1, 1, index));
            store.append(entries, IOFlushed::noop()).await.unwrap();
            let expected: Vec<_> = (4..=6).map(|index| blank_ent::<C>(1, 1, index)).collect();
            assert_eq!(expected, apply.try_get_log_entries(4..=6).await.unwrap());
            assert_eq!(expected, replication.limited_get_log_entries(4, 7).await.unwrap());
            let streamed: Vec<_> = apply.entries_stream(4..=6).await.try_collect().await.unwrap();
            assert_eq!(expected, streamed);
        }

        tracing::info!(
            first = 3,
            last = 5,
            "forward overlapping ranges with their original limits"
        );
        {
            let expected: Vec<_> = (3..=5).map(|index| blank_ent::<C>(1, 1, index)).collect();
            assert_eq!(expected, apply.try_get_log_entries(3..6).await.unwrap());
            assert_eq!(expected[..1], replication.limited_get_log_entries(3, 6).await.unwrap());
            let stats = apply.stats().unwrap();
            assert_eq!((1, 1), (stats.try_get_hits, stats.try_get_misses));
            assert_eq!((1, 1), (stats.limited_get_hits, stats.limited_get_misses));
        }
    });
}

#[test]
fn bypasses_the_cache_during_append_then_publishes_before_flush() {
    C::run(async {
        let mut store = HotTailCache::new(GatedLog::default(), 3);
        let mut reader = store.get_log_reader().await;
        store.append([blank_ent::<C>(1, 1, 1)], IOFlushed::noop()).await.unwrap();
        let (resume, wait) = oneshot::channel();
        store.log.inner.after_write = Some(wait);
        let (tx, mut flushed) = C::oneshot();
        let new = blank_ent::<C>(2, 1, 1);

        tracing::info!(index = 1, "read the new entry from storage while append is suspended");
        {
            let mut append = pin!(store.append([new.clone()], IOFlushed::signal(tx)));
            assert!(poll!(append.as_mut()).is_pending());
            assert_eq!(
                std::slice::from_ref(&new),
                reader.try_get_log_entries(1..2).await.unwrap().as_slice()
            );
            assert_eq!(1, reader.stats().unwrap().try_get_misses);
            resume.send(Ok(())).unwrap();
            append.await.unwrap();
        }

        tracing::info!(index = 1, "serve the new entry from cache without reporting durability");
        {
            assert!((&mut flushed).now_or_never().is_none());
            assert_eq!(vec![new], reader.try_get_log_entries(1..2).await.unwrap());
            assert_eq!(1, reader.stats().unwrap().try_get_hits);
            store.log.inner.flush.take().unwrap().io_completed(Ok(()));
            flushed.await.unwrap().unwrap();
        }
    });
}

#[test]
fn discards_entries_after_failed_or_cancelled_append() {
    C::run(async {
        for cancel in [false, true] {
            let mut store = HotTailCache::new(GatedLog::default(), 3);
            let mut reader = store.get_log_reader().await;
            store.append([blank_ent::<C>(1, 1, 1)], IOFlushed::noop()).await.unwrap();
            let (resume, wait) = oneshot::channel();
            store.log.inner.after_write = Some(wait);
            let new = blank_ent::<C>(2, 1, 1);

            tracing::info!(
                index = 1,
                cancel,
                "interrupt append after the backend changes the entry"
            );
            {
                let mut append = pin!(store.append([new.clone()], IOFlushed::noop()));
                assert!(poll!(append.as_mut()).is_pending());
                if !cancel {
                    resume.send(Err(io::Error::other("append failed"))).unwrap();
                    assert_eq!("append failed", append.await.unwrap_err().to_string());
                }
            }

            tracing::info!(index = 1, cancel, "verify readers never reuse the stale cache");
            {
                assert_eq!(vec![new], reader.try_get_log_entries(1..2).await.unwrap());
                let stats = reader.stats().unwrap();
                assert_eq!((0, 1), (stats.try_get_hits, stats.try_get_misses));
                let entry = blank_ent::<C>(2, 1, 2);
                store.append([entry.clone()], IOFlushed::noop()).await.unwrap();
                assert_eq!(vec![entry], reader.try_get_log_entries(2..3).await.unwrap());
                assert_eq!(1, reader.stats().unwrap().try_get_hits);
            }
        }
    });
}

#[test]
fn handles_zero_capacity_and_the_last_index() {
    C::run(async {
        tracing::info!(capacity = 0, "disable caching but keep reader operations");
        {
            let mut store = HotTailCache::new(MemLog::default(), 0);
            let entry = blank_ent::<C>(1, 1, 0);
            store.append([entry.clone()], IOFlushed::noop()).await.unwrap();
            let mut reader = store.get_log_reader().await;
            assert!(reader.stats().is_none());
            assert_eq!(vec![entry], reader.try_get_log_entries(0..1).await.unwrap());
        }

        tracing::info!(index = u64::MAX, "serve and purge the last index without overflow");
        {
            let mut store = HotTailCache::new(MemLog::default(), 2);
            let entry = blank_ent::<C>(1, 1, u64::MAX);
            store.append([entry.clone()], IOFlushed::noop()).await.unwrap();
            let range = (Bound::Included(u64::MAX), Bound::Included(u64::MAX));
            assert_eq!(vec![entry], store.try_get_log_entries(range).await.unwrap());
            assert_eq!(1, store.get_log_reader().await.stats().unwrap().try_get_hits);
            store.purge(log_id(1, 1, u64::MAX)).await.unwrap();
            assert!(store.try_get_log_entries(range).await.unwrap().is_empty());
        }
    });
}

/// A store with a distinct reader and independently controllable write and flush completion.
#[derive(Default)]
struct GatedLog {
    log: MemLog,
    after_write: Option<oneshot::Receiver<io::Result<()>>>,
    flush: Option<IOFlushed<C>>,
}

impl RaftLogStorage<C> for GatedLog {
    type LogReader = PrefixReader;

    async fn get_log_state(&mut self) -> io::Result<LogState<C>> {
        self.log.get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        PrefixReader(self.log.get_log_reader().await)
    }

    async fn save_vote(&mut self, vote: &VoteOf<C>) -> io::Result<()> {
        self.log.save_vote(vote).await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> io::Result<()>
    where
        I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        self.log.append(entries, IOFlushed::noop()).await?;
        if let Some(after_write) = self.after_write.take() {
            after_write.await.unwrap()?;
            self.flush = Some(callback);
        } else {
            callback.io_completed(Ok(()));
        }
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<C>>) -> io::Result<()> {
        self.log.truncate_after(last_log_id).await
    }

    async fn purge(&mut self, log_id: LogIdOf<C>) -> io::Result<()> {
        self.log.purge(log_id).await
    }
}

struct PrefixReader(MemLog);

impl RaftLogReader<C> for PrefixReader {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> io::Result<Vec<EntryOf<C>>>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        self.0.try_get_log_entries(range).await
    }

    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> io::Result<Vec<EntryOf<C>>> {
        let mut entries = self.0.try_get_log_entries(start..end).await?;
        entries.truncate(1);
        Ok(entries)
    }

    async fn read_vote(&mut self) -> io::Result<Option<VoteOf<C>>> {
        self.0.read_vote().await
    }
}
