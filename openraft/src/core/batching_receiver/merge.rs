/// How a message merges with the messages after it in a [`BatchingReceiver`].
///
/// [`BatchingReceiver`]: crate::core::batching_receiver::BatchingReceiver
pub(crate) trait Merge: Sized {
    /// Returns whether the messages after this one may merge into it.
    ///
    /// [`BatchingReceiver`] returns any other message without waiting for more.
    ///
    /// [`BatchingReceiver`]: crate::core::batching_receiver::BatchingReceiver
    fn starts_batch(&self) -> bool;

    /// Merges `next`, the message right after this batch, into it, or returns `next` unchanged if
    /// the two cannot merge.
    fn merge(&mut self, next: Self) -> Result<(), Self>;
}
