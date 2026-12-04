use crate::RaftTypeConfig;
use crate::StorageError;
use crate::raft_state::IOId;
use crate::storage::IOCompletionKind;
use crate::storage::IOCompletions;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::alias::WatchSenderOf;
use crate::type_config::async_runtime::watch::WatchSender;

pub(crate) type IOCompletionReceiver<C> = WatchReceiverOf<C, Result<IOCompletions<C>, StorageError<C>>>;

/// Publishes durable vote and log progress and retains the first fatal local storage error.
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

    pub(crate) fn complete(&self, io_id: IOId<C>, kind: IOCompletionKind) {
        self.0.send_if_modified(|state| {
            let Ok(completed) = state else { return false };
            completed.update(io_id, kind)
        });
    }

    /// Store the first fatal local storage error and return the error held by the watch.
    ///
    /// Later successes and failures leave that error in place.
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

    pub(crate) fn first_error(&self) -> Option<StorageError<C>> {
        match &*self.0.borrow_watched() {
            Ok(_) => None,
            Err(error) => Some(error.clone()),
        }
    }
}
