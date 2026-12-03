use std::io;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::ready;
use std::vec;

use futures_util::FutureExt;
use futures_util::Stream;

use super::feeder::Chunk;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::TryRecvError;
use crate::base::BoxFuture;
use crate::entry::RaftEntry;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::MpscReceiverOf;

type ChunkReceiver<C> = MpscReceiverOf<C, Chunk<C>>;

/// The entries of the apply range `since..end`, taken in index order from the chunks that the
/// feeder reads.
///
/// It ends at `end`, or after it yields a read error. A chunk that is already queued is taken
/// without waiting; only a wait for the next chunk boxes a receive.
pub(super) struct RangeEntries<'a, C>
where C: RaftTypeConfig
{
    /// The chunk receiver, while no receive is pending; a pending receive holds it.
    chunks: Option<&'a mut ChunkReceiver<C>>,
    pending: Option<BoxFuture<'a, (&'a mut ChunkReceiver<C>, Option<Chunk<C>>)>>,
    buffer: vec::IntoIter<EntryOf<C>>,
    /// The index of the next entry to yield.
    next: u64,
    end: u64,
    read_error: Option<StorageError<C>>,
}

impl<'a, C> RangeEntries<'a, C>
where C: RaftTypeConfig
{
    pub(super) fn new(chunks: &'a mut ChunkReceiver<C>, since: u64, end: u64) -> Self {
        Self {
            chunks: Some(chunks),
            pending: None,
            buffer: Vec::new().into_iter(),
            next: since,
            end,
            read_error: None,
        }
    }

    /// The read error that ended the stream, if any.
    pub(super) fn take_read_error(&mut self) -> Option<StorageError<C>> {
        self.read_error.take()
    }

    /// The index of the first entry of the range that the stream has not yielded, if any.
    pub(super) fn unconsumed(&self) -> Option<u64> {
        (self.next < self.end).then_some(self.next)
    }

    /// Takes the next chunk, or `None` when it is not there yet and a receive is pending.
    fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Chunk<C>>> {
        if let Some(pending) = self.pending.as_mut() {
            let (chunks, chunk) = ready!(pending.poll_unpin(cx));
            self.pending = None;
            self.chunks = Some(chunks);
            return Poll::Ready(chunk);
        }

        let chunks = self.chunks.as_mut().expect("the receiver is back once no receive is pending");
        match chunks.try_recv() {
            Ok(chunk) => Poll::Ready(Some(chunk)),
            Err(TryRecvError::Disconnected) => Poll::Ready(None),
            Err(TryRecvError::Empty) => {
                let chunks = self.chunks.take().expect("the receiver is here");
                self.pending = Some(Box::pin(async move {
                    let chunk = chunks.recv().await;
                    (chunks, chunk)
                }));
                self.poll_chunk(cx)
            }
        }
    }
}

// Nothing in it is pinned in place: the pending receive is pinned in its own box, so the stream
// can move even when the entries cannot.
impl<C> Unpin for RangeEntries<'_, C> where C: RaftTypeConfig {}

impl<C> Stream for RangeEntries<'_, C>
where C: RaftTypeConfig
{
    type Item = Result<EntryOf<C>, io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(entry) = this.buffer.next() {
                this.next = entry.index() + 1;
                return Poll::Ready(Some(Ok(entry)));
            }
            if this.read_error.is_some() || this.next >= this.end {
                return Poll::Ready(None);
            }

            let chunk = ready!(this.poll_chunk(cx)).unwrap_or_else(|| {
                let err = C::err_from_string("the feeder stopped before it read this entry");
                Err(StorageError::read_log_at_index(this.next, err))
            });
            match chunk {
                Ok(entries) => this.buffer = entries.into_iter(),
                Err(err) => {
                    let item = io::Error::other(err.to_string());
                    this.read_error = Some(err);
                    return Poll::Ready(Some(Err(item)));
                }
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        if self.read_error.is_some() {
            return (0, Some(0));
        }
        let buffered = self.buffer.len();
        let unread = usize::try_from(self.end.saturating_sub(self.next)).ok();
        (buffered, unread)
    }
}
