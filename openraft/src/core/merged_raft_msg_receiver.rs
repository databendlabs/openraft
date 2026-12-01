//! Batching receiver for RaftMsg that merges consecutive ClientWrite messages.
//!
//! This module provides [`BatchRaftMsgReceiver`], a [`BatchingReceiver`] that merges consecutive
//! `RaftMsg::ClientWrite` messages with mergeable [`WriteOption`]s into a single message,
//! improving throughput by reducing per-message overhead.
//!
//! [`WriteOption`]: crate::raft::WriteOption

use std::time::Duration;

use crate::RaftTypeConfig;
use crate::async_runtime::TryRecvError;
use crate::core::batching_receiver::BatchingReceiver;
use crate::core::batching_receiver::Merge;
use crate::core::raft_msg::RaftMsg;
use crate::errors::Fatal;
use crate::type_config::alias::MpscReceiverOf;

/// A receiver wrapper that batches consecutive `RaftMsg::ClientWrite` messages.
///
/// When receiving messages, this receiver merges consecutive `ClientWrite` messages
/// whose `write_option`s are mergeable into a single message. This batching
/// reduces per-message processing overhead and improves write throughput.
///
/// # Batching Rules
///
/// - Only `RaftMsg::ClientWrite` messages are batched
/// - A message is merged only if [`WriteOption::merge()`] merges its `write_option` with the
///   batch's; the batch is then proposed with the merged option
/// - A non-`ClientWrite` message, or a `ClientWrite` that does not merge, stops the batching and is
///   buffered for the next receive
/// - A batch holds at most `capacity` input messages, counting the first one. `Raft::new` sets it
///   from `Config::api_batch_capacity`, 4096 by default. One message can carry several payloads,
///   and a capacity of 0 or 1 merges no message.
/// - A batch waits for more messages until one deadline, `linger` after its first message; see
///   [`try_recv()`](Self::try_recv)
///
/// # Usage Pattern
///
/// ```ignore
/// // Wait for at least one message
/// receiver.ensure_buffered().await?;
///
/// // Process all available messages (with batching)
/// while let Some(msg) = receiver.try_recv().await? {
///     handle_msg(msg);
/// }
/// ```
///
/// [`WriteOption::merge()`]: crate::raft::WriteOption::merge
pub(crate) struct BatchRaftMsgReceiver<C>
where C: RaftTypeConfig
{
    inner: BatchingReceiver<C, RaftMsg<C>>,
}

impl<C> BatchRaftMsgReceiver<C>
where C: RaftTypeConfig
{
    /// Creates a new batching receiver given:
    /// - mpsc receiver channel
    /// - capacity
    /// - linger
    pub(crate) fn new(receiver: MpscReceiverOf<C, RaftMsg<C>>, capacity: u64, linger: Duration) -> Self {
        Self {
            inner: BatchingReceiver::new(receiver, capacity, linger),
        }
    }

    /// Waits until at least one message is available in the buffer.
    ///
    /// If the buffer is empty, this method blocks until a message arrives from the
    /// underlying receiver. If the buffer already contains a message, returns immediately.
    ///
    /// Returns `Err(Fatal::Stopped)` if every sender is dropped and no message remains.
    pub(crate) async fn ensure_buffered(&mut self) -> Result<(), Fatal<C>> {
        if self.inner.peek().await.is_none() {
            tracing::info!("all rx_api senders are dropped");
            return Err(Fatal::Stopped);
        }

        Ok(())
    }

    /// Receives a message, and merges the mergeable `ClientWrite` messages that follow it.
    ///
    /// Returns `Ok(None)` at once if no message is buffered or queued, and
    /// `Err(Fatal::Stopped)` if the sender is dropped and no message remains.
    ///
    /// If the message is a `ClientWrite`, this call can wait: it merges the queued messages and,
    /// with a positive linger, those that arrive before the batch's deadline, `linger` after the
    /// first message. A full batch, a message that cannot be merged, or the drop of every sender
    /// returns the batch before the deadline. With a linger of 0, it merges only the messages
    /// already queued.
    pub(crate) async fn try_recv(&mut self) -> Result<Option<RaftMsg<C>>, Fatal<C>> {
        match self.inner.try_recv().await {
            Ok(msg) => Ok(Some(msg)),
            Err(TryRecvError::Empty) => {
                tracing::debug!("all RaftMsg are processed, wait for more");
                Ok(None)
            }
            Err(TryRecvError::Disconnected) => {
                tracing::debug!("rx_api is disconnected, quit");
                Err(Fatal::Stopped)
            }
        }
    }
}

/// Merges consecutive `ClientWrite` messages whose `write_option`s merge.
impl<C> Merge for RaftMsg<C>
where C: RaftTypeConfig
{
    fn starts_batch(&self) -> bool {
        matches!(self, RaftMsg::ClientWrite { .. })
    }

    /// Merges `next` if it is a `ClientWrite` whose `write_option` merges with this batch's. The
    /// batch then takes the merged option and appends the payloads and responders of `next`.
    fn merge(&mut self, next: Self) -> Result<(), Self> {
        let RaftMsg::ClientWrite {
            payloads,
            responders,
            write_option,
            ..
        } = self
        else {
            return Err(next);
        };

        let merged_option = match &next {
            RaftMsg::ClientWrite {
                write_option: next_option,
                ..
            } => write_option.merge(next_option),
            _ => None,
        };

        let Some(merged_option) = merged_option else {
            return Err(next);
        };

        let RaftMsg::ClientWrite {
            payloads: next_payloads,
            responders: next_responders,
            ..
        } = next
        else {
            unreachable!("only a ClientWrite has a write option to merge");
        };

        *write_option = merged_option;
        payloads.extend(next_payloads);
        responders.extend(next_responders);
        Ok(())
    }
}

#[cfg(test)]
mod merged_raft_msg_receiver_test;
