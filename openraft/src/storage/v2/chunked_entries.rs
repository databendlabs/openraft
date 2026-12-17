//! The stream that the default [`RaftLogReader::entries_stream()`] returns.

use std::future::Future;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::ops::RangeInclusive;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::ready;
use std::vec;

use futures_util::Stream;
use pin_project_lite::pin_project;

use crate::RaftTypeConfig;
use crate::entry::RaftEntry;
use crate::storage::RaftLogReader;
use crate::type_config::alias::EntryOf;

/// Entries of the first read of a range.
const FIRST_CHUNK_ENTRIES: u64 = 64;

/// Entries of a read at most; each read after the first doubles up to this.
const MAX_CHUNK_ENTRIES: u64 = 1024;

pin_project! {
    /// The log entries of an index range, read in chunks as the stream is polled.
    ///
    /// A chunk is read only after the consumer has taken every entry of the one before. `read`
    /// makes each read: it takes the reader `LR` and returns it with the entries that
    /// [`RaftLogReader::try_get_log_entries()`] read. [`Cursor`] decides which range to read.
    pub(crate) struct ChunkedEntries<C, LR, F, Fut>
    where C: RaftTypeConfig
    {
        // The reader, while no read is pending; a pending read holds it.
        reader: Option<LR>,
        read: F,
        #[pin]
        pending: Option<Fut>,
        buffer: vec::IntoIter<EntryOf<C>>,
        cursor: Cursor,
    }
}

impl<C, LR, F, Fut> ChunkedEntries<C, LR, F, Fut>
where C: RaftTypeConfig
{
    pub(crate) fn new<RB>(reader: LR, range: RB, read: F) -> Self
    where RB: RangeBounds<u64> {
        Self {
            reader: Some(reader),
            read,
            pending: None,
            buffer: Vec::new().into_iter(),
            cursor: Cursor::new(range),
        }
    }
}

impl<C, LR, F, Fut> Stream for ChunkedEntries<C, LR, F, Fut>
where
    C: RaftTypeConfig,
    F: FnMut(LR, RangeInclusive<u64>) -> Fut,
    Fut: Future<Output = (LR, Result<Vec<EntryOf<C>>, io::Error>)>,
{
    type Item = Result<EntryOf<C>, io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut this = self.project();
        loop {
            if let Some(entry) = this.buffer.next() {
                return Poll::Ready(Some(Ok(entry)));
            }

            if let Some(pending) = this.pending.as_mut().as_pin_mut() {
                let (reader, read) = ready!(pending.poll(cx));
                this.pending.set(None);
                *this.reader = Some(reader);

                let advanced = read.and_then(|entries| {
                    let indexes = entries.first().zip(entries.last()).map(|(f, l)| (f.index(), l.index()));
                    this.cursor.advance(indexes)?;
                    Ok(entries)
                });
                match advanced {
                    Ok(entries) => *this.buffer = entries.into_iter(),
                    Err(err) => {
                        this.cursor.finish();
                        return Poll::Ready(Some(Err(err)));
                    }
                }
                continue;
            }

            let Some(range) = this.cursor.next_read() else {
                return Poll::Ready(None);
            };
            let reader = this.reader.take().expect("the reader is back once no read is pending");
            this.pending.set(Some((this.read)(reader, range)));
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let buffered = self.buffer.len();
        let upper = self.cursor.unread().and_then(|unread| unread.checked_add(buffered));
        (buffered, upper)
    }
}

/// Reads `range` with [`RaftLogReader::try_get_log_entries()`], and returns the reader with what
/// it read.
pub(crate) async fn read_chunk<C, LR>(
    reader: &mut LR,
    range: RangeInclusive<u64>,
) -> (&mut LR, Result<Vec<EntryOf<C>>, io::Error>)
where
    C: RaftTypeConfig,
    LR: RaftLogReader<C> + ?Sized,
{
    let read = reader.try_get_log_entries(range).await;
    (reader, read)
}

/// What a [`Cursor`] reads next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// A chunk from `next`.
    Chunk,
    /// The rest of the range in one read: no read has returned an entry yet.
    Rest,
    /// Nothing.
    Done,
}

/// Which indexes of a range are left to read, and the range of each read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cursor {
    /// The first index that no read has covered.
    next: u64,
    /// The last index of the range.
    last: u64,
    /// Entries of the next chunk.
    chunk: u64,
    /// Whether a read has returned an entry.
    found: bool,
    plan: Plan,
}

impl Cursor {
    fn new<RB>(range: RB) -> Self
    where RB: RangeBounds<u64> {
        let first = match range.start_bound() {
            Bound::Included(x) => Some(*x),
            Bound::Excluded(x) => x.checked_add(1),
            Bound::Unbounded => Some(0),
        };
        let last = match range.end_bound() {
            Bound::Included(x) => Some(*x),
            Bound::Excluded(x) => x.checked_sub(1),
            Bound::Unbounded => Some(u64::MAX),
        };
        let (next, last, plan) = match (first, last) {
            (Some(first), Some(last)) if first <= last => (first, last, Plan::Chunk),
            _ => (0, 0, Plan::Done),
        };
        Self {
            next,
            last,
            chunk: FIRST_CHUNK_ENTRIES,
            found: false,
            plan,
        }
    }

    /// The range of the next read, or `None` when nothing is left to read.
    fn next_read(&self) -> Option<RangeInclusive<u64>> {
        match self.plan {
            Plan::Chunk => {
                let chunk_last = self.next.saturating_add(self.chunk - 1).min(self.last);
                Some(self.next..=chunk_last)
            }
            Plan::Rest => Some(self.next..=self.last),
            Plan::Done => None,
        }
    }

    /// Moves past the read of [`Self::next_read()`], which returned entries from the first to the
    /// last index of `indexes`, or none.
    ///
    /// A read that does not start where the one before ended is an error: the log changed between
    /// the two reads, so an entry is missing or repeated.
    fn advance(&mut self, indexes: Option<(u64, u64)>) -> Result<(), io::Error> {
        let Some(read) = self.next_read() else {
            return Ok(());
        };
        let read_last = *read.end();

        let Some((first, last)) = indexes else {
            // Before the first entry, the entries of an empty read can be purged, or the read can
            // be past the last entry: read the rest at once to tell. After it, the log ends here.
            self.plan = if self.found || self.plan == Plan::Rest || read_last == self.last {
                Plan::Done
            } else {
                Plan::Rest
            };
            return Ok(());
        };

        if self.found && first != self.next {
            self.plan = Plan::Done;
            return Err(io::Error::other(format!(
                "the log changed between two reads: the read of {:?} starts at index {}, not at {}",
                read, first, self.next
            )));
        }
        self.found = true;

        // A read that ends before its last index reached the end of the log.
        if self.plan == Plan::Rest || last < read_last || read_last == self.last {
            self.plan = Plan::Done;
        } else {
            self.next = read_last + 1;
            self.chunk = (self.chunk * 2).min(MAX_CHUNK_ENTRIES);
        }
        Ok(())
    }

    /// Reads nothing more, as after an error.
    fn finish(&mut self) {
        self.plan = Plan::Done;
    }

    /// How many indexes are left to read, or `None` if the count does not fit in `usize`.
    fn unread(&self) -> Option<usize> {
        if self.plan == Plan::Done {
            return Some(0);
        }
        let unread = (self.last - self.next).checked_add(1)?;
        usize::try_from(unread).ok()
    }
}

#[cfg(test)]
mod chunked_entries_prop_test;
#[cfg(test)]
mod chunked_entries_test;
