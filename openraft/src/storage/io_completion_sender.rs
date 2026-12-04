use crate::RaftTypeConfig;
use crate::StorageError;
use crate::raft_state::IOId;
use crate::storage::IOCompletions;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::alias::WatchSenderOf;
use crate::type_config::async_runtime::watch::WatchSender;

pub(crate) type IOCompletionReceiver<C> = WatchReceiverOf<C, Result<IOCompletions<C>, StorageError<C>>>;

/// Publishes local I/O completions atomically with the first storage error.
#[derive(Clone)]
pub(crate) struct IOCompletionSender<C>(WatchSenderOf<C, Result<IOCompletions<C>, StorageError<C>>>)
where C: RaftTypeConfig;

impl<C> IOCompletionSender<C>
where C: RaftTypeConfig
{
    pub(crate) fn channel() -> (Self, IOCompletionReceiver<C>) {
        let (tx, rx) = C::watch_channel(Ok(IOCompletions::default()));
        (Self(tx), rx)
    }

    pub(crate) fn complete(&self, io_id: IOId<C>, appended: bool) {
        self.0.send_if_modified(|state| {
            let Ok(completed) = state else { return false };
            completed.update(io_id, appended)
        });
    }

    /// Keep the first error for both the forwarder and a caller that must stop immediately.
    pub(crate) fn fail(&self, mut error: StorageError<C>) -> StorageError<C> {
        self.0.send_if_modified(|state| {
            if let Err(first) = state {
                error = first.clone();
                return false;
            }
            *state = Err(error.clone());
            true
        });
        error
    }
}
