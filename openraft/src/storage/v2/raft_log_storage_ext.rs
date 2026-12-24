use openraft_macros::add_async_trait;

use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::errors::StorageIOResult;
use crate::storage::IOFlushed;
use crate::storage::RaftLogStorage;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;

/// Extension trait for RaftLogStorage to provide utility methods.
///
/// All methods in this trait are provided with a default implementation.
#[add_async_trait]
pub trait RaftLogStorageExt<C>: RaftLogStorage<C>
where C: RaftTypeConfig
{
    /// Blocking mode appends log entries to the storage.
    ///
    /// It blocks until the callback is called by the underlying storage implementation.
    async fn blocking_append<I>(&mut self, entries: I) -> Result<(), StorageError<C>>
    where
        I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let (tx, rx) = C::oneshot();

        let callback = IOFlushed::<C>::signal(tx);
        self.append(entries, callback).await.sto_write_logs()?;

        let result = rx.await.map_err(|_e| StorageError::write_logs(C::err_from_string("callback channel closed")))?;

        result.map_err(|e| StorageError::write_logs(C::err_from_error(&e)))
    }
}

impl<C, T> RaftLogStorageExt<C> for T
where
    T: RaftLogStorage<C>,
    C: RaftTypeConfig,
{
}

#[cfg(test)]
mod tests {
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::entry::RaftEntry;
    use crate::storage::RaftLogReader;
    use crate::storage::RaftLogStorageExt;
    use crate::storage::testing::MemLog;
    use crate::type_config::TypeConfigExt;
    use crate::type_config::alias::EntryOf;

    #[test]
    fn test_blocking_append_appends_the_entries() {
        UTConfig::<()>::run(async {
            let mut log = MemLog::default();
            let entries = [1, 2].map(|i| EntryOf::<UTConfig>::new_blank(log_id(1, 1, i)));

            log.blocking_append(entries.clone()).await.unwrap();

            assert_eq!(entries.to_vec(), log.try_get_log_entries(..).await.unwrap());
        });
    }
}
