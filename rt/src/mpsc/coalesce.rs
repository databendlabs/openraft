use openraft_macros::since;

/// How a message merges with the message after it in a [`BatchingReceiver`].
///
/// [`BatchingReceiver`]: crate::mpsc::BatchingReceiver
#[since(version = "0.10.3")]
pub trait Coalesce: Sized {
    /// Merges `next`, the message right after this batch, into it, or returns `next` unchanged if
    /// the two cannot merge.
    fn coalesce(&mut self, next: Self) -> Result<(), Self>;
}
