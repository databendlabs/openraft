//! A function told when the flush of an append finishes.

use std::fmt;
use std::sync::Arc;

/// A function that `raft_log`'s flush worker thread calls when the flush of an append finishes,
/// with the first and last index of the appended entries, just before it reports the result to
/// openraft.
///
/// It is meant for tracing, such as timing each append's flush. It runs on the flush worker, so a
/// slow function delays every later flush. Set it with [`WalLogStore::with_flush_observer`].
///
/// [`WalLogStore::with_flush_observer`]: crate::WalLogStore::with_flush_observer
#[derive(Clone)]
pub struct FlushObserver {
    observe: Arc<dyn Fn(u64, u64) + Send + Sync>,
}

impl FlushObserver {
    /// Wrap `observe`, which receives the first and last index of each flushed append.
    pub fn new<F>(observe: F) -> Self
    where F: Fn(u64, u64) + Send + Sync + 'static {
        Self {
            observe: Arc::new(observe),
        }
    }

    pub(crate) fn observe(&self, first: u64, last: u64) {
        (self.observe)(first, last)
    }
}

impl fmt::Debug for FlushObserver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FlushObserver")
    }
}
