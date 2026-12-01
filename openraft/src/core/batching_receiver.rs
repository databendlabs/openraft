//! A channel receiver that merges adjacent messages into batches.

mod merge;

use std::ops::Add;
use std::time::Duration;

use rt::AsyncRuntime;

pub(crate) use self::merge::Merge;
use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::TryRecvError;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::MpscReceiverOf;

/// Receives messages from an mpsc channel and merges adjacent ones into batches.
///
/// The message type decides through [`Merge`] which messages start a batch and which of the
/// messages after them join it. A batch:
///
/// - holds at most `capacity` input messages, counting the first one, so a capacity of 0 or 1
///   merges no message;
/// - waits for more messages until one deadline, `linger` after its first message. A message that
///   is already queued joins even after the deadline, because each receive checks the queue first;
/// - is returned before the deadline once it is full, once a message does not merge into it, or
///   once every sender is dropped.
///
/// A message that does not merge is kept, and the next receive returns it first, so messages keep
/// their order. When every sender is dropped, the pending batch is returned at once, and the next
/// receive reports that the input has ended.
pub(crate) struct BatchingReceiver<C, T>
where
    C: RaftTypeConfig,
    T: OptionalSend,
{
    /// A message received from `inner` but not yet returned, such as one that did not merge into
    /// the previous batch.
    buffered: Option<T>,

    /// The most input messages a batch holds, counting the first one.
    capacity: u64,

    /// How long after its first message a batch waits for more, unless it is returned earlier.
    linger: Duration,

    inner: MpscReceiverOf<C, T>,
}

impl<C, T> BatchingReceiver<C, T>
where
    C: RaftTypeConfig,
    T: Merge + OptionalSend,
{
    pub(crate) fn new(inner: MpscReceiverOf<C, T>, capacity: u64, linger: Duration) -> Self {
        Self {
            buffered: None,
            capacity,
            linger,
            inner,
        }
    }

    /// Waits for a message and returns it without receiving it.
    ///
    /// Returns `None` if every sender is dropped and no message remains. Cancelling the returned
    /// future is as safe as cancelling `recv()` on the inner receiver.
    pub(crate) async fn peek(&mut self) -> Option<&T> {
        if self.buffered.is_none() {
            self.buffered = self.inner.recv().await;
        }

        self.buffered.as_ref()
    }

    /// Receives the next message, with the messages after it that merge into it.
    ///
    /// Returns [`TryRecvError::Empty`] at once if no message is buffered or queued, and
    /// [`TryRecvError::Disconnected`] if every sender is dropped and no message remains. A message
    /// that starts a batch can make this call wait until the batch's deadline.
    pub(crate) async fn try_recv(&mut self) -> Result<T, TryRecvError> {
        let mut batch = match self.buffered.take() {
            Some(msg) => msg,
            None => self.inner.try_recv()?,
        };

        if batch.starts_batch() {
            self.merge_following(&mut batch).await;
        }

        Ok(batch)
    }

    /// Merges the messages after `batch` into it until it is full, a message does not merge, no
    /// message is queued after the deadline, or every sender is dropped.
    async fn merge_following(&mut self, batch: &mut T) {
        debug_assert!(self.buffered.is_none());

        let deadline = C::now().add(self.linger);
        for _ in 1..self.capacity {
            // `Empty` means the deadline passed. `Disconnected` means no message can join the
            // batch, so it is returned without waiting for the deadline.
            let Ok(next) = C::AsyncRuntime::mpsc_recv_deadline(&mut self.inner, deadline).await else {
                return;
            };

            if let Err(next) = batch.merge(next) {
                self.buffered = Some(next);
                return;
            }
        }
    }
}

#[cfg(test)]
mod batching_receiver_test;
