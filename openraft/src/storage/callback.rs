//! Callbacks used by Storage API

use std::io;

use crate::RaftTypeConfig;
use crate::StorageError;
use crate::raft_state::IOId;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::OneshotSenderOf;
use crate::type_config::alias::WatchSenderOf;
use crate::type_config::async_runtime::oneshot::OneshotSender;
use crate::type_config::async_runtime::watch::WatchSender;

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

    /// A callback that sends a notification through a channel when IO completes.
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
    /// The IO ID to send when the IO completes.
    io_id: IOId<C>,

    /// The channel to send the IO completion result through.
    tx: WatchSenderOf<C, Result<IOId<C>, StorageError<C>>>,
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

    pub(crate) fn new(io_id: IOId<C>, tx: WatchSenderOf<C, Result<IOId<C>, StorageError<C>>>) -> Self {
        Self::Notify(IOFlushedNotify { io_id, tx })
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
            Self::Notify(IOFlushedNotify { io_id, tx }) => {
                let new_value = match result {
                    Err(e) => {
                        let sto_err = Self::make_storage_error(&io_id, e);
                        Err(sto_err)
                    }
                    Ok(_) => {
                        tracing::debug!("{}: IOFlushed completed: {}", func_name!(), io_id);
                        Ok(io_id)
                    }
                };

                // Use send_if_modified to ensure error permanence:
                // once the value becomes Err, never change back to Ok
                let modified = tx.send_if_modified(move |current| {
                    if current.is_err() {
                        // Already in error state, don't modify
                        tracing::debug!("IO completion ignored: already in error state");
                        return false;
                    }

                    // `RaftLogStorage::append()` may complete out of order: it is allowed to
                    // flush on its own task, so two appends race and the older one may report
                    // last. This value is a watermark that is only ever read as "the latest
                    // completed IO", and the reader keeps no history, so letting an older
                    // `IOId` overwrite a newer one silently discards the newer completion.
                    if let (Ok(new_io_id), Ok(current_io_id)) = (&new_value, &*current)
                        && new_io_id <= current_io_id
                    {
                        tracing::debug!(
                            "IO completion ignored: {} is not newer than the flushed {}",
                            new_io_id,
                            current_io_id
                        );
                        return false;
                    }

                    // Update to new value
                    *current = new_value;
                    true
                });

                if !modified {
                    tracing::debug!("IO completion not sent: channel state unchanged");
                }
            }
        }
    }

    /// Figure out the error subject and verb from the IO ID.
    fn make_storage_error(io_id: &IOId<C>, e: io::Error) -> StorageError<C> {
        tracing::error!("io_completed: IOFlushed error: {}, while flushing IO: {}", e, io_id);

        let subject = io_id.subject();
        let verb = io_id.verb();
        StorageError::from_io_error(subject, verb, e)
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
    use crate::ErrorSubject;
    use crate::ErrorVerb;
    use crate::Vote;
    use crate::async_runtime::watch::WatchReceiver;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::type_config::TypeConfigExt;
    use crate::vote::raft_vote::RaftVoteExt;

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
            let term1 = IOId::<UTConfig>::new_log_io(Vote::new_committed(1, 1).to_committed(), Some(log_id(1, 1, 1)));
            let term2 = IOId::<UTConfig>::new_log_io(Vote::new_committed(2, 1).to_committed(), Some(log_id(2, 1, 2)));

            let (tx, rx) = UTConfig::<()>::watch_channel(Ok(term1.clone()));

            IOFlushed::new(term2.clone(), tx.clone()).io_completed(Ok(()));
            assert_eq!(Ok(term2.clone()), *rx.borrow_watched());

            // The term-1 append finishes last; it must not roll the watermark back.
            IOFlushed::new(term1, tx).io_completed(Ok(()));
            assert_eq!(Ok(term2), *rx.borrow_watched());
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
            let initial = IOId::<UTConfig>::new_log_io(Vote::new_committed(1, 1).to_committed(), None);
            let older = IOId::<UTConfig>::new_log_io(Vote::new_committed(1, 1).to_committed(), Some(log_id(1, 1, 1)));
            let newer = IOId::<UTConfig>::new_log_io(Vote::new_committed(2, 1).to_committed(), Some(log_id(2, 1, 2)));
            let later_ok =
                IOId::<UTConfig>::new_log_io(Vote::new_committed(3, 1).to_committed(), Some(log_id(3, 1, 3)));
            let later_err =
                IOId::<UTConfig>::new_log_io(Vote::new_committed(3, 1).to_committed(), Some(log_id(3, 1, 4)));

            let (tx, rx) = UTConfig::<()>::watch_channel(Ok(initial));

            tracing::info!(%newer, "the newer append completes first and publishes its IO id");
            {
                IOFlushed::new(newer.clone(), tx.clone()).io_completed(Ok(()));
                assert_eq!(Ok(newer.clone()), *rx.borrow_watched());
            }

            tracing::info!(%older, current = %newer, "the older append fails after the newer success");
            let first_error = {
                IOFlushed::new(older, tx.clone()).io_completed(Err(io::Error::other("older append failed")));

                let observed = rx.borrow_watched().clone();
                let err = observed.expect_err("the older failure must replace the newer success");

                let msg = err.to_string();
                let want_prefix = format!(
                    "when {:?} {:?}: ",
                    ErrorVerb::Write,
                    ErrorSubject::<UTConfig>::Log(log_id(1, 1, 1))
                );
                assert!(
                    msg.starts_with(&want_prefix),
                    "the error must name the write of the older log id: {msg}"
                );
                assert!(
                    msg.ends_with("older append failed"),
                    "the error must keep the I/O error message: {msg}"
                );

                err
            };

            tracing::info!(%later_ok, "a later success must not clear the first error");
            {
                IOFlushed::new(later_ok, tx.clone()).io_completed(Ok(()));
                assert_eq!(Err(first_error.clone()), *rx.borrow_watched());
            }

            tracing::info!(%later_err, "a later, different failure must not replace the first error");
            {
                IOFlushed::new(later_err, tx).io_completed(Err(io::Error::other("later append failed")));
                assert_eq!(Err(first_error), *rx.borrow_watched());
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
