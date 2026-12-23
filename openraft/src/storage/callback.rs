//! Callbacks used by Storage API

use std::io;

use crate::RaftTypeConfig;
use crate::StorageError;
use crate::raft_state::IOId;
use crate::storage::IOCompletionKind;
use crate::storage::IOCompletionSender;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::CommittedVoteOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::OneshotSenderOf;
use crate::type_config::async_runtime::oneshot::OneshotSender;

/// Type alias for log flush callback (deprecated).
#[deprecated(since = "0.10.0", note = "Use `IOFlushed` instead")]
pub type LogFlushed<C> = IOFlushed<C>;

/// A callback for completion of io operation to [`RaftLogStorage`].
///
/// [`RaftLogStorage::append`] receives one with the entries to append. The storage reports the
/// result through [`io_completed`](Self::io_completed): `Ok(())` once the entries are persisted on
/// disk, or `Err` if appending or persisting them fails.
///
/// [`RaftLogStorage`]: `crate::storage::RaftLogStorage`
/// [`RaftLogStorage::append`]: `crate::storage::RaftLogStorage::append`
pub enum IOFlushed<C>
where C: RaftTypeConfig
{
    /// A placeholder that does nothing when `io_completed` is called.
    ///
    /// Use this when an IO operation completes but no callback is expected.
    Noop,

    /// Reports the result of a log append on the local I/O completion watch.
    Notify(IOFlushedNotify<C>),

    /// A simple signal that notifies completion with just the result status.
    ///
    /// This is used when only completion notification is needed without log ID
    /// or other detailed information. It propagates the IO result (success or error).
    Signal(OneshotSenderOf<C, Result<(), io::Error>>),
}

/// Inner struct holding the notification data for [`IOFlushed::Notify`].
///
/// This struct is public but has private fields, preventing external construction.
pub struct IOFlushedNotify<C>
where C: RaftTypeConfig
{
    committed_vote: CommittedVoteOf<C>,
    last_log_id: LogIdOf<C>,
    local_io_completion_tx: IOCompletionSender<C>,
}

impl<C> IOFlushed<C>
where C: RaftTypeConfig
{
    /// Create a no-op callback that does nothing when `io_completed` is called.
    pub fn noop() -> Self {
        Self::Noop
    }

    /// Create a signal callback that sends the IO result when complete.
    ///
    /// This is used for simpler use cases where only success/failure is needed.
    pub fn signal(tx: OneshotSenderOf<C, Result<(), io::Error>>) -> Self {
        Self::Signal(tx)
    }

    pub(crate) fn for_append(
        committed_vote: CommittedVoteOf<C>,
        last_log_id: LogIdOf<C>,
        local_io_completion_tx: IOCompletionSender<C>,
    ) -> Self {
        Self::Notify(IOFlushedNotify {
            committed_vote,
            last_log_id,
            local_io_completion_tx,
        })
    }

    /// Report log io completion event (deprecated); see [`io_completed`](Self::io_completed).
    #[deprecated(since = "0.10.0", note = "Use `io_completed` instead")]
    pub fn log_io_completed(self, result: Result<(), io::Error>) {
        self.io_completed(result)
    }

    /// Report log io completion event.
    ///
    /// Call it with `Ok(())` only after the entries passed to [`RaftLogStorage::append`] are
    /// persisted on disk. Entries that are only readable, such as entries kept in memory while a
    /// background task writes them, are not persisted yet. Call it with `Err` if appending or
    /// persisting the entries fails.
    ///
    /// It may be called before or after `append` returns; see [`RaftLogStorage::append`] for the
    /// full contract.
    ///
    /// [`RaftLogStorage::append`]: `crate::storage::RaftLogStorage::append`
    pub fn io_completed(self, result: Result<(), io::Error>) {
        match self {
            Self::Noop => {}
            Self::Signal(tx) => {
                tx.send(result).ok();
            }
            Self::Notify(append) => match result {
                Ok(()) => {
                    let io_id = IOId::new_log_io(append.committed_vote, Some(append.last_log_id));
                    tracing::debug!("{}: IOFlushed completed: {}", func_name!(), io_id);
                    append.local_io_completion_tx.complete(io_id, IOCompletionKind::AppendEntries);
                }
                Err(cause) => {
                    tracing::error!(
                        %cause,
                        vote = %append.committed_vote,
                        last_log_id = %append.last_log_id,
                        "log append flush failed"
                    );
                    let source = C::err_from_error(&cause);
                    let error = StorageError::write_log_entry(append.last_log_id, source);
                    append.local_io_completion_tx.fail(error);
                }
            },
        }
    }
}

/// A oneshot callback for completion of applying logs to the state machine.
pub struct LogApplied<C>
where C: RaftTypeConfig
{
    last_log_id: LogIdOf<C>,
    tx: OneshotSenderOf<C, Result<(LogIdOf<C>, Vec<C::R>), StorageError<C>>>,
}

impl<C> LogApplied<C>
where C: RaftTypeConfig
{
    #[allow(dead_code)]
    pub(crate) fn new(
        last_log_id: LogIdOf<C>,
        tx: OneshotSenderOf<C, Result<(LogIdOf<C>, Vec<C::R>), StorageError<C>>>,
    ) -> Self {
        Self { last_log_id, tx }
    }

    /// Report apply io completion event.
    ///
    /// It will be called when the log is successfully applied to the state machine or an error
    /// occurs.
    pub fn completed(self, result: Result<Vec<C::R>, StorageError<C>>) {
        let res = match result {
            Ok(x) => {
                tracing::debug!("LogApplied up to {}", self.last_log_id);
                let resp = (self.last_log_id.clone(), x);
                self.tx.send(Ok(resp))
            }
            Err(e) => {
                tracing::error!("LogApplied error: {}, while applying up to {}", e, self.last_log_id);
                self.tx.send(Err(e))
            }
        };

        if let Err(_e) = res {
            tracing::error!("failed to send apply complete event, last_log_id: {}", self.last_log_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vote;
    use crate::async_runtime::watch::WatchReceiver;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::storage::IOCompletions;
    use crate::vote::raft_vote::RaftVoteExt;

    #[test]
    #[allow(deprecated)]
    fn test_io_flushed_log_io_completed_reports_the_result() {
        UTConfig::<()>::run(async {
            let (tx, rx) = UTConfig::<()>::oneshot();
            let callback = IOFlushed::<UTConfig>::signal(tx);
            callback.log_io_completed(Err(io::Error::other("disk full")));

            let result = rx.await.unwrap();
            assert_eq!("disk full", result.unwrap_err().to_string());
        });
    }

    #[test]
    fn test_log_applied_sends_the_responses() {
        UTConfig::<()>::run(async {
            let (tx, rx) = UTConfig::<()>::oneshot();
            let applied = LogApplied::<UTConfig>::new(log_id(1, 2, 3), tx);
            applied.completed(Ok(vec![(), ()]));

            assert_eq!(Ok((log_id(1, 2, 3), vec![(), ()])), rx.await.unwrap());
        });
    }

    #[test]
    fn test_io_flushed_noop() {
        UTConfig::<()>::run(async {
            let callback = IOFlushed::<UTConfig>::noop();
            // Should not panic or do anything
            callback.io_completed(Ok(()));
        });
    }

    #[test]
    fn test_io_flushed_noop_with_error() {
        UTConfig::<()>::run(async {
            let callback = IOFlushed::<UTConfig>::noop();
            // Should not panic even with error
            callback.io_completed(Err(io::Error::other("test error")));
        });
    }

    #[test]
    fn test_io_flushed_signal_success() {
        UTConfig::<()>::run(async {
            let (tx, rx) = UTConfig::<()>::oneshot();
            let callback = IOFlushed::<UTConfig>::signal(tx);

            callback.io_completed(Ok(()));

            let result = rx.await;
            assert!(result.is_ok());
            assert!(result.unwrap().is_ok());
        });
    }

    #[test]
    fn test_io_flushed_signal_with_error() {
        UTConfig::<()>::run(async {
            let (tx, rx) = UTConfig::<()>::oneshot();
            let callback = IOFlushed::<UTConfig>::signal(tx);

            // Signal sends the error result
            callback.io_completed(Err(io::Error::other("test error")));

            let result = rx.await;
            assert!(result.is_ok());
            let io_result = result.unwrap();
            assert!(io_result.is_err());
            assert_eq!(io_result.unwrap_err().kind(), io::ErrorKind::Other);
        });
    }

    /// `RaftLogStorage::append()` may report completions out of order, and the watched value
    /// keeps no history, so an older `IOId` must not replace a newer one.
    #[test]
    fn test_io_flushed_notify_keeps_the_newest_io_id() {
        UTConfig::<()>::run(async {
            let (tx, rx) = IOCompletionSender::<UTConfig>::channel();
            let term1 = Vote::new_committed(1, 1).to_committed();
            let term2 = Vote::new_committed(2, 1).to_committed();
            let last_log = log_id(1, 1, 2);
            let older = IOFlushed::for_append(term1, log_id(1, 1, 1), tx.clone());
            let newer = IOFlushed::for_append(term2.clone(), last_log, tx);

            newer.io_completed(Ok(()));
            let io_id = IOId::new_log_io(term2, Some(last_log));
            let expected = Ok(IOCompletions {
                flushed_io_id: Some(io_id.clone()),
                last_append_io_id: Some(io_id),
            });
            let observed = rx.borrow_watched().clone();
            assert_eq!(expected, observed);

            // The term-1 append finishes last; it must not roll the watermark back.
            older.io_completed(Ok(()));
            let observed = rx.borrow_watched().clone();
            assert_eq!(expected, observed);
        });
    }

    /// A storage error must override a newer successful completion, so that a failed node
    /// never reports progress.
    ///
    /// `RaftLogStorage::append()` may report completions out of order, so an older append can
    /// fail after a newer one has reported success. The first error then stays, whatever
    /// completes later.
    #[test]
    fn test_io_flushed_notify_keeps_the_error() {
        UTConfig::<()>::run(async {
            let older = log_id(0, 2, 1);
            let newer = log_id(2, 1, 2);
            let later_ok = log_id(3, 1, 3);
            let later_err = log_id(3, 1, 4);
            let term1 = Vote::new_committed(1, 1).to_committed();
            let term2 = Vote::new_committed(2, 1).to_committed();
            let term3 = Vote::new_committed(3, 1).to_committed();
            let (tx, rx) = IOCompletionSender::<UTConfig>::channel();
            let older_append = IOFlushed::for_append(term1, older, tx.clone());
            let newer_append = IOFlushed::for_append(term2.clone(), newer, tx.clone());

            tracing::info!(%newer, "the newer append completes first and publishes its IO id");
            {
                newer_append.io_completed(Ok(()));
                let io_id = IOId::new_log_io(term2, Some(newer));
                let expected = Ok(IOCompletions {
                    flushed_io_id: Some(io_id.clone()),
                    last_append_io_id: Some(io_id),
                });
                let observed = rx.borrow_watched().clone();
                assert_eq!(expected, observed);
            }

            tracing::info!(%older, current = %newer, "the older append fails after the newer success");
            let expected_failure = {
                let cause = io::Error::other("older append failed");
                let source = UTConfig::<()>::err_from_error(&cause);
                let expected = Err(StorageError::write_log_entry(older, source));
                older_append.io_completed(Err(cause));
                let observed = rx.borrow_watched().clone();
                assert_eq!(expected, observed);
                expected
            };

            tracing::info!(%later_ok, "a later success must not clear the first error");
            {
                let append = IOFlushed::for_append(term3.clone(), later_ok, tx.clone());
                append.io_completed(Ok(()));
                let observed = rx.borrow_watched().clone();
                assert_eq!(expected_failure, observed);
            }

            tracing::info!(%later_err, "a later, different failure must not replace the first error");
            {
                let append = IOFlushed::for_append(term3, later_err, tx);
                let cause = io::Error::other("later append failed");
                append.io_completed(Err(cause));
                let observed = rx.borrow_watched().clone();
                assert_eq!(expected_failure, observed);
            }
        });
    }

    #[test]
    fn test_io_flushed_signal_receiver_dropped() {
        UTConfig::<()>::run(async {
            let (tx, rx) = UTConfig::<()>::oneshot();
            drop(rx);

            let callback = IOFlushed::<UTConfig>::signal(tx);
            // Should not panic when receiver is dropped
            callback.io_completed(Ok(()));
        });
    }
}
