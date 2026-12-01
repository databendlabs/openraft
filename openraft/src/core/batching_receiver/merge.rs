/// How a message merges with the message after it in a [`BatchingReceiver`].
///
/// [`BatchingReceiver`]: crate::core::batching_receiver::BatchingReceiver
pub(crate) trait Merge: Sized {
    /// Merges `next`, the message right after this batch, into it, or returns `next` unchanged if
    /// the two cannot merge.
    fn merge(&mut self, next: Self) -> Result<(), Self>;
}
