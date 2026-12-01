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

/// Receives messages from an mpsc channel and merges each one with the messages after it.
///
/// [`Merge::merge()`] decides whether the next message joins a batch. A batch:
///
/// - holds at most `capacity` input messages, counting the first one, so a capacity of 0 or 1
///   merges no message;
/// - waits for the next message until one deadline, `linger` after its first message. A message
///   that is already queued joins even after the deadline, because each receive checks the queue
///   first;
/// - is returned before the deadline once it is full, once the next message does not merge into it,
///   or once every sender is dropped.
///
/// A message that does not merge stays pending, and the next receive returns it first, so messages
/// keep their order.
pub(crate) struct BatchingReceiver<C, T>
where
    C: RaftTypeConfig,
    T: OptionalSend,
{
    inner: MpscReceiverOf<C, T>,

    /// A message received from `inner` but not returned yet.
    pending: Option<T>,

    /// The most input messages a batch holds, counting the first one.
    capacity: u64,

    /// How long after its first message a batch waits for the next one.
    linger: Duration,
}

impl<C, T> BatchingReceiver<C, T>
where
    C: RaftTypeConfig,
    T: Merge + OptionalSend,
{
    pub(crate) fn new(inner: MpscReceiverOf<C, T>, capacity: u64, linger: Duration) -> Self {
        Self {
            inner,
            pending: None,
            capacity,
            linger,
        }
    }

    /// Waits until the receiver holds a message, without receiving it, so that a `select` can wake
    /// up for it.
    ///
    /// Returns `false` if every sender is dropped and no message remains. Cancelling the returned
    /// future is as safe as cancelling `recv()` on the inner receiver.
    ///
    /// A `true` return does not mean a batch is ready: with a positive linger, the next
    /// [`try_recv()`](Self::try_recv) can still wait for more messages.
    pub(crate) async fn wait_non_empty(&mut self) -> bool {
        if self.pending.is_none() {
            self.pending = self.inner.recv().await;
        }

        self.pending.is_some()
    }

    /// Receives the pending message and merges as many of the messages after it as the batch
    /// takes.
    ///
    /// Returns [`TryRecvError::Empty`] at once if no message is pending or queued, and
    /// [`TryRecvError::Disconnected`] if every sender is dropped and no message remains.
    /// Otherwise, it can wait until the batch's deadline.
    pub(crate) async fn try_recv(&mut self) -> Result<T, TryRecvError> {
        let mut batch = match self.pending.take() {
            Some(msg) => msg,
            None => self.inner.try_recv()?,
        };

        let deadline = C::now().add(self.linger);
        for _ in 1..self.capacity {
            // `Empty` means the deadline passed. `Disconnected` means no message can join the
            // batch, so it is returned without waiting for the deadline.
            let Ok(next) = C::AsyncRuntime::mpsc_recv_deadline(&mut self.inner, deadline).await else {
                break;
            };

            if let Err(next) = batch.merge(next) {
                self.pending = Some(next);
                break;
            }
        }

        Ok(batch)
    }
}

#[cfg(test)]
mod batching_receiver_test;
