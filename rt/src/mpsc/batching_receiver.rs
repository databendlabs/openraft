use std::time::Duration;

use openraft_macros::since;

use crate::AsyncRuntime;
use crate::Instant;
use crate::Mpsc;
use crate::MpscReceiver;
use crate::OptionalSend;
use crate::TryRecvError;
use crate::mpsc::Coalesce;

/// Receives messages from an MPSC channel and merges each one with the messages after it.
///
/// [`Coalesce::coalesce()`] decides whether the next message joins a batch. A batch:
///
/// - holds at most `capacity` input messages, counting the first one, so a capacity of 0 or 1
///   merges no message;
/// - waits for the next message until one deadline, `linger` after its first message. A message
///   that is already queued joins even after the deadline, because each receive checks the queue
///   first. A linger that the clock cannot add to the current instant sets no deadline;
/// - is returned before the deadline once it is full, once the next message does not merge into it,
///   or once every sender is dropped.
///
/// A message that does not merge stays held, and the next receive returns it first, so messages
/// keep their order.
///
/// ```rust,ignore
/// let mut rx = BatchingReceiver::<Rt, _>::new(rx, 64, Duration::from_millis(1));
/// while rx.wait_non_empty().await {
///     while let Ok(batch) = rx.try_recv().await {
///         handle(batch);
///     }
/// }
/// ```
#[since(version = "0.10.3")]
pub struct BatchingReceiver<Rt, T>
where
    Rt: AsyncRuntime,
    T: OptionalSend,
{
    inner: <Rt::Mpsc as Mpsc>::Receiver<T>,

    /// A message received from `inner` but not returned yet.
    held: Option<T>,

    /// The most input messages a batch holds, counting the first one.
    capacity: u64,

    /// How long after its first message a batch waits for the next one.
    linger: Duration,
}

impl<Rt, T> BatchingReceiver<Rt, T>
where
    Rt: AsyncRuntime,
    T: Coalesce + OptionalSend,
{
    /// Wraps `inner` to return batches of at most `capacity` messages, each waiting for more
    /// messages at most `linger` after its first one.
    #[since(version = "0.10.3")]
    pub fn new(inner: <Rt::Mpsc as Mpsc>::Receiver<T>, capacity: u64, linger: Duration) -> Self {
        Self {
            inner,
            held: None,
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
    #[since(version = "0.10.3")]
    pub async fn wait_non_empty(&mut self) -> bool {
        if self.held.is_none() {
            self.held = self.inner.recv().await;
        }

        self.held.is_some()
    }

    /// Receives the held message and merges as many of the messages after it as the batch takes.
    ///
    /// Returns [`TryRecvError::Empty`] at once if no message is held or queued, and
    /// [`TryRecvError::Disconnected`] if every sender is dropped and no message remains.
    /// Otherwise, it can wait until the batch's deadline.
    #[since(version = "0.10.3")]
    pub async fn try_recv(&mut self) -> Result<T, TryRecvError> {
        let mut batch = match self.held.take() {
            Some(msg) => msg,
            None => self.inner.try_recv()?,
        };

        let deadline = Rt::Instant::now().checked_add(self.linger);
        for _ in 1..self.capacity {
            // `None` means that the deadline passed or every sender is dropped: no more message
            // can join the batch.
            let next = match deadline {
                Some(deadline) => Rt::mpsc_recv_deadline(&mut self.inner, deadline).await.ok(),
                None => self.inner.recv().await,
            };

            let Some(next) = next else {
                break;
            };

            if let Err(next) = batch.coalesce(next) {
                self.held = Some(next);
                break;
            }
        }

        Ok(batch)
    }
}
