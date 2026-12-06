use display_more::DisplayOptionExt;
use futures_util::TryStreamExt;
use futures_util::future::try_join;
use tracing::Instrument;

use crate::RaftLogReader;
use crate::RaftSnapshotBuilder;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::OneshotSender;
use crate::core::ApplyResult;
use crate::core::notification::Notification;
use crate::core::sm::Command;
use crate::core::sm::Response;
use crate::core::sm::apply_batch::ApplyBatch;
use crate::core::sm::command_receiver::CommandReceiver;
use crate::core::sm::handle::Handle;
use crate::entry::RaftEntry;
use crate::errors::StorageIOResult;
use crate::raft_state::IOId;
use crate::storage::IOCompletionKind;
use crate::storage::IOCompletionSender;
use crate::storage::RaftStateMachine;
use crate::storage::v2::entry_responder::EntryResponderBuilder;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::JoinHandleOf;
use crate::type_config::alias::MpscReceiverOf;
use crate::type_config::alias::MpscSenderOf;
use crate::type_config::alias::OneshotSenderOf;
use crate::type_config::alias::SnapshotOf;
use crate::type_config::async_runtime::mpsc::MpscSender;

mod feeder;
mod range_entries;
mod work;

use self::feeder::Chunk;
use self::feeder::Feeder;
use self::range_entries::RangeEntries;
use self::work::Work;

pub(crate) struct Worker<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    /// The ID of this Raft node, used to tag worker logs for correlation with core logs.
    id: C::NodeId,

    /// The application state machine implementation.
    state_machine: SM,

    /// Send back the result of the command to RaftCore.
    resp_tx: MpscSenderOf<C, Notification<C>>,
    local_io_completion_tx: IOCompletionSender<C>,
}

impl<C, SM> Worker<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    /// Spawn a new state machine worker, return a controlling handle.
    pub(crate) fn spawn<LR>(
        id: C::NodeId,
        state_machine: SM,
        log_reader: LR,
        resp_tx: MpscSenderOf<C, Notification<C>>,
        local_io_completion_tx: IOCompletionSender<C>,
        cmd_channel: (MpscSenderOf<C, Command<C, SM>>, CommandReceiver<C, SM>),
        span: tracing::Span,
    ) -> Handle<C, SM>
    where
        LR: RaftLogReader<C>,
    {
        let (cmd_tx, cmd_rx) = cmd_channel;

        let worker = Worker {
            id,
            state_machine,
            resp_tx,
            local_io_completion_tx,
        };

        let join_handle = worker.do_spawn(log_reader, cmd_rx, span);

        Handle { cmd_tx, join_handle }
    }

    fn do_spawn<LR>(self, reader: LR, commands: CommandReceiver<C, SM>, span: tracing::Span) -> JoinHandleOf<C, ()>
    where LR: RaftLogReader<C> {
        let future = async move {
            if let Err(error) = self.worker_loop(reader, commands).await {
                tracing::error!(%error, "state machine worker failed");
            }
        };
        C::spawn(future.instrument(span))
    }

    /// Drive two owned, channel-connected stages in the existing worker task.
    #[tracing::instrument(level = "debug", skip_all, fields(id = %self.id))]
    async fn worker_loop<LR>(self, reader: LR, commands: CommandReceiver<C, SM>) -> Result<(), StorageError<C>>
    where LR: RaftLogReader<C> {
        let (work_tx, work_rx) = C::mpsc(WORK_CHANNEL_SIZE);
        let (chunk_tx, chunk_rx) = C::mpsc(CHUNK_CHANNEL_SIZE);

        // The feeder borrows the receiver for RaftCore's commands. This task keeps the receiver
        // open until it records any storage error on the watch. RaftCore can then read that
        // error if its command send fails when the receiver drops.
        let mut commands = commands.peekable();
        let local_io_completion_tx = self.local_io_completion_tx.clone();
        let feed_stage = Feeder::new(&mut commands, reader, work_tx, chunk_tx);

        let feed_future = feed_stage.run();
        let apply_future = self.apply_loop(work_rx, chunk_rx);

        let result = try_join(feed_future, apply_future).await;
        result.map_err(|error| local_io_completion_tx.fail(error))?;
        Ok(())
    }

    /// Run a command other than `Apply`.
    async fn run_command(&mut self, cmd: Command<C, SM>) -> Result<(), StorageError<C>> {
        match cmd {
            Command::BuildSnapshot => {
                tracing::info!("{}: build snapshot", func_name!());

                // It is a read operation and is spawned, and it responds in another task
                self.build_snapshot(self.resp_tx.clone()).await;
            }
            Command::GetSnapshot { tx } => {
                tracing::info!("{}: get snapshot", func_name!());

                self.get_snapshot(tx).await?;
                // GetSnapshot does not respond to RaftCore
            }
            Command::InstallFullSnapshot {
                log_io_id: io_id,
                snapshot,
            } => {
                tracing::info!("{}: install complete snapshot", func_name!());

                let meta = snapshot.meta.clone();
                self.state_machine
                    .install_snapshot(&meta, snapshot.snapshot)
                    .await
                    .sto_write_snapshot(Some(meta.signature()))?;
                self.local_io_completion_tx.complete(IOId::Log(io_id), IOCompletionKind::UpdateIOProgress);

                tracing::info!("Done install complete snapshot, meta: {}", meta);

                let res = Response::InstallSnapshot(meta);
                self.resp_tx.send(Notification::sm(res)).await.ok();
            }
            Command::Apply { .. } => {
                unreachable!("Apply is handled by the worker loop");
            }
            Command::ExternalFunc { func } => {
                tracing::debug!("{}: run user defined ExternalFunc", func_name!());
                func(&mut self.state_machine).await;
            }
        }
        Ok(())
    }

    /// Apply `batch` with one `apply()` call, which takes its entries from `chunks` as the feeder
    /// reads them.
    ///
    /// A read error that ends the stream is reported as that read error, whatever `apply()`
    /// returns. An `apply()` that returns `Ok` before the stream reaches the end of the batch fails
    /// the worker, instead of reporting entries it did not take as applied.
    #[tracing::instrument(level = "debug", skip_all)]
    async fn apply(
        state_machine: &mut SM,
        chunks: &mut MpscReceiverOf<C, Chunk<C>>,
        batch: ApplyBatch<C>,
    ) -> Result<ApplyResult<C>, StorageError<C>> {
        let since = batch.since();
        let end = batch.end();
        let last = batch.last;

        let mut entries = RangeEntries::new(chunks, since, end);

        // Convert Vec to an iterator for efficient matching
        let mut responder_iter = batch.client_resp_channels.into_iter().peekable();

        // Attach each responder to the entry at its index.
        let strm = (&mut entries).map_ok(move |entry: EntryOf<C>| {
            let log_index = entry.index();

            // Check if the next responder matches this log index
            let responder = if responder_iter.peek().map(|(idx, _)| *idx) == Some(log_index) {
                responder_iter.next().map(|(_, r)| r)
            } else {
                None
            };

            let item = EntryResponderBuilder { entry, responder };

            tracing::debug!("Applying entry to state machine: {}", item);

            let (ent, responder) = item.into_parts();

            (ent, responder)
        });

        let applied = state_machine.apply(Box::pin(strm)).await;

        if let Some(read_error) = entries.take_read_error() {
            return Err(read_error);
        }
        applied.sto_apply(last.clone())?;
        if let Some(index) = entries.unconsumed() {
            let err = C::err_from_string(format!(
                "apply() returned Ok before it took the entries from index {} to {}",
                index,
                end - 1
            ));
            return Err(StorageError::apply(last, err));
        }

        let resp = ApplyResult {
            since,
            end,
            last_applied: last,
        };

        Ok(resp)
    }

    /// Build a snapshot by requesting a builder from the state machine.
    ///
    /// This method calls
    /// [`try_create_snapshot_builder(false)`](`RaftStateMachine::try_create_snapshot_builder`)
    /// to allow the state machine to defer snapshot creation based on operational conditions.
    /// If deferred (`None` returned), a `BuildSnapshotDone(None)` response is sent to RaftCore.
    ///
    /// Building snapshot is a read-only operation that runs in a spawned task. This parallelization
    /// depends on the [`RaftSnapshotBuilder`] implementation: The builder must:
    /// - hold a consistent view of the state machine that won't be affected by further writes such
    ///   as applying a log entry,
    /// - or it must be able to acquire a lock that prevents any write operations.
    #[tracing::instrument(level = "info", skip_all)]
    async fn build_snapshot(&mut self, resp_tx: MpscSenderOf<C, Notification<C>>) {
        let builder = self.state_machine.try_create_snapshot_builder(false).await;

        let Some(mut builder) = builder else {
            tracing::info!("{}: snapshot building is refused by state machine", func_name!());
            let res = Response::BuildSnapshotDone(None);
            resp_tx.send(Notification::sm(res)).await.ok();
            return;
        };

        let local_io_completion_tx = self.local_io_completion_tx.clone();
        let _handle = C::spawn(async move {
            let res = builder.build_snapshot().await.sto_write_snapshot(None);
            match res {
                Ok(snapshot) => {
                    let res = Response::BuildSnapshotDone(Some(snapshot.meta));
                    resp_tx.send(Notification::sm(res)).await.ok();
                }
                Err(error) => {
                    local_io_completion_tx.fail(error);
                }
            }
        });
        tracing::info!("{}: returning; spawned building snapshot task", func_name!());
    }

    #[tracing::instrument(level = "info", skip_all)]
    async fn get_snapshot(
        &mut self,
        tx: OneshotSenderOf<C, Option<SnapshotOf<C, SM::SnapshotData>>>,
    ) -> Result<(), StorageError<C>> {
        tracing::info!("{}", func_name!());

        let snapshot = self.state_machine.get_current_snapshot().await.sto_read_snapshot(None)?;

        tracing::info!(
            "sending back snapshot: meta: {}",
            snapshot.as_ref().map(|s| &s.meta).display()
        );
        tx.send(snapshot).ok();
        Ok(())
    }

    /// Publish a completed apply even while the next batch is still being read.
    async fn apply_and_notify(
        state_machine: &mut SM,
        resp_tx: &MpscSenderOf<C, Notification<C>>,
        chunks: &mut MpscReceiverOf<C, Chunk<C>>,
        batch: ApplyBatch<C>,
    ) -> Result<(), StorageError<C>> {
        let applied = Self::apply(state_machine, chunks, batch).await?;
        let res = Response::Apply(applied);
        resp_tx.send(Notification::sm(res)).await.ok();
        Ok(())
    }

    async fn apply_loop(
        mut self,
        incoming: MpscReceiverOf<C, Work<C, SM>>,
        mut chunks: MpscReceiverOf<C, Chunk<C>>,
    ) -> Result<(), StorageError<C>> {
        let mut incoming = incoming.peekable();
        while let Some(mut work) = incoming.recv().await {
            work.coalesce(&mut incoming);
            match work {
                Work::Apply(batch) => {
                    Self::apply_and_notify(&mut self.state_machine, &self.resp_tx, &mut chunks, batch).await?;
                }
                Work::Barrier { command, finished } => {
                    self.run_command(command).await?;
                    finished.send(()).ok();
                }
            }
        }
        Ok(())
    }
}

/// Entries of one read at most. A batch of up to this many entries takes one read, as it did
/// before `apply()` took entries as they were read; a larger one streams to `apply()` a chunk at a
/// time.
const CHUNK_ENTRIES: u64 = 1024;

/// Chunks read and not yet taken by `apply()`. With the chunk `apply()` is taking and the one being
/// read, the worker holds at most six chunks of entries. A batch reaches the apply stage only with
/// its first chunk, so this also bounds how many queued batches one `apply()` call can merge.
const CHUNK_CHANNEL_SIZE: usize = 4;

/// Batches and barriers queued for the apply stage; they hold no entry.
const WORK_CHANNEL_SIZE: usize = 64;

#[cfg(test)]
mod worker_test;
