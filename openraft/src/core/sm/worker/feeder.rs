use super::CHUNK_ENTRIES;
use super::work::Work;
use crate::RaftLogReader;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::MpscSender;
use crate::async_runtime::mpsc::PeekableReceiver;
use crate::core::sm::Command;
use crate::core::sm::apply_batch::ApplyBatch;
use crate::core::sm::command_receiver::CommandReceiver;
use crate::entry::RaftEntry;
use crate::storage::RaftStateMachine;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::MpscSenderOf;

/// The entries of one read of an apply batch, or why the read failed.
pub(super) type Chunk<C> = Result<Vec<EntryOf<C>>, StorageError<C>>;

/// Feed the apply stage in command order: pass each command on, and read the entries of each
/// apply batch in chunks with the only log reader.
///
/// An apply batch goes to the apply stage once its first chunk is read: `apply()` starts with that
/// chunk, and the apply stage merges only batches whose reads have returned, so a ready batch never
/// waits for a read that has not. The chunk channel bounds how far reads run ahead of `apply()`.
pub(super) struct Feeder<'a, C, SM, LR>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
    LR: RaftLogReader<C>,
{
    commands: &'a mut PeekableReceiver<CommandReceiver<C, SM>, Command<C, SM>>,
    reader: LR,
    output: MpscSenderOf<C, Work<C, SM>>,
    chunks: MpscSenderOf<C, Chunk<C>>,
}

impl<'a, C, SM, LR> Feeder<'a, C, SM, LR>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
    LR: RaftLogReader<C>,
{
    pub(super) fn new(
        commands: &'a mut PeekableReceiver<CommandReceiver<C, SM>, Command<C, SM>>,
        reader: LR,
        output: MpscSenderOf<C, Work<C, SM>>,
        chunks: MpscSenderOf<C, Chunk<C>>,
    ) -> Self {
        Self {
            commands,
            reader,
            output,
            chunks,
        }
    }

    pub(super) async fn run(mut self) -> Result<(), StorageError<C>> {
        while let Some(command) = self.commands.recv().await {
            if let Command::Apply {
                first,
                last,
                client_resp_channels,
            } = command
            {
                let mut batch = ApplyBatch::new(first, last, client_resp_channels);
                self.coalesce(&mut batch);
                let read = self.read_chunks(batch).await;
                if !read {
                    return Ok(());
                }
            } else {
                let acknowledged = self.barrier(command).await;
                if !acknowledged {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Merge the contiguous `Apply` commands that are already queued into `batch`.
    fn coalesce(&mut self, batch: &mut ApplyBatch<C>) {
        while let Ok(Command::Apply { first, .. }) = self.commands.try_peek() {
            if first.index() != batch.end() {
                break;
            }
            let Ok(Command::Apply {
                first,
                last,
                client_resp_channels,
            }) = self.commands.try_recv()
            else {
                unreachable!("the peeked command remains in the receiver");
            };
            let next = ApplyBatch::new(first, last, client_resp_channels);
            batch.extend(next);
        }
    }

    /// Read the entries of `batch` in chunks of up to [`CHUNK_ENTRIES`], send each chunk to the
    /// apply stage, and send `batch` itself after its first chunk.
    ///
    /// Returns `false` after a failed read, or when the apply stage is gone: the feeder stops, and
    /// the apply stage reports the failure.
    async fn read_chunks(&mut self, batch: ApplyBatch<C>) -> bool {
        let end = batch.end();
        let mut next = batch.since();
        let mut unsent = Some(batch);
        while next < end {
            let chunk_end = end.min(next.saturating_add(CHUNK_ENTRIES));
            let chunk = match self.reader.try_get_log_entries(next..chunk_end).await {
                Ok(entries) => exact::<C>(next, chunk_end, entries),
                Err(err) => Err(StorageError::read_log_at_index(next, C::err_from_error(&err))),
            };
            let failed = chunk.is_err();
            if self.chunks.send(chunk).await.is_err() {
                return false;
            }
            if let Some(batch) = unsent.take()
                && self.output.send(Work::Apply(batch)).await.is_err()
            {
                return false;
            }
            if failed {
                return false;
            }
            next = chunk_end;
        }
        true
    }

    async fn barrier(&mut self, command: Command<C, SM>) -> bool {
        let (finished, acknowledged) = C::oneshot();
        let work = Work::Barrier { command, finished };
        let sent = self.output.send(work).await;
        if sent.is_err() {
            return false;
        }
        let result = acknowledged.await;
        result.is_ok()
    }
}

/// Check that a read of `since..end` returned exactly the entries at those indexes, in builds with
/// debug assertions.
///
/// The entries of an apply batch are committed and not yet applied, so the log holds every one
/// of them: neither the purged entries nor the entries after the last one that
/// [`RaftLogReader::try_get_log_entries()`] may leave out can be in the range. A missing entry is
/// a read error at its index.
///
/// Builds without debug assertions return the entries unchecked. A store that leaves out a
/// committed entry has a bug or is damaged, and must report that as an error itself.
fn exact<C>(since: u64, end: u64, entries: Vec<EntryOf<C>>) -> Chunk<C>
where C: RaftTypeConfig {
    if !cfg!(debug_assertions) {
        return Ok(entries);
    }

    let mismatch = (since..end).zip(&entries).find(|(index, entry)| entry.index() != *index);
    let missing = match mismatch {
        Some((index, _)) => Some(index),
        None if (entries.len() as u64) < end - since => Some(since + entries.len() as u64),
        None if (entries.len() as u64) > end - since => Some(end),
        None => None,
    };
    let Some(index) = missing else {
        return Ok(entries);
    };
    let err = C::err_from_string(format!(
        "reading the committed log entries {}..{} returned {} entries, without the entry at index {}",
        since,
        end,
        entries.len(),
        index
    ));
    Err(StorageError::read_log_at_index(index, err))
}
