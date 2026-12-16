use std::ops::Range;

use openraft_macros::add_async_trait;
use openraft_macros::since;

use crate::LogIdOptionExt;
use crate::OptionalSend;
use crate::RaftLogReader;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::entry::RaftEntry;
use crate::errors::StorageIOResult;
use crate::storage::IOFlushed;
use crate::storage::RaftLogStorage;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;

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
        I: IntoIterator<Item = C::Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let (tx, rx) = C::oneshot();

        let callback = IOFlushed::<C>::signal(tx);
        self.append(entries, callback).await.sto_write_logs()?;

        let result = rx.await.map_err(|_e| StorageError::write_logs(C::err_from_string("callback channel closed")))?;

        result.map_err(|e| StorageError::write_logs(C::err_from_error(&e)))
    }

    /// Return the last membership entry whose index is in `range`, `[start, end)`, or `None` if
    /// the range holds none.
    ///
    /// Indexes that the log store does not hold, purged or past its last entry, are skipped, so
    /// `range` may end at `u64::MAX`. Entries are read backward from the end of the range, 64 at a
    /// time, until a membership entry is found.
    ///
    /// To find the membership entry before a found one, search again with the found entry's index
    /// as `end`. [`StorageHelper::get_membership()`] reads the last two this way at startup,
    /// starting after the state machine's last applied log ID.
    ///
    /// [`StorageHelper::get_membership()`]: crate::storage::StorageHelper::get_membership
    #[since(version = "0.10.3")]
    async fn last_membership_in_log(
        &mut self,
        range: Range<u64>,
    ) -> Result<Option<StoredMembershipOf<C>>, StorageError<C>> {
        let st = self.get_log_state().await.sto_read_logs()?;

        let start = std::cmp::max(range.start, st.last_purged_log_id.next_index());
        let mut end = std::cmp::min(range.end, st.last_log_id.next_index());

        tracing::info!("load membership from log: [{}..{})", start, end);

        let step = 64;
        let mut log_reader = self.get_log_reader().await;

        while start < end {
            let step_start = std::cmp::max(start, end.saturating_sub(step));
            let entries = log_reader.try_get_log_entries(step_start..end).await.sto_read_logs()?;

            for ent in entries.iter().rev() {
                if let Some(mem) = ent.get_membership() {
                    return Ok(Some(StoredMembershipOf::<C>::new(Some(ent.log_id()), mem)));
                }
            }

            end = step_start;
        }

        Ok(None)
    }
}

impl<C, T> RaftLogStorageExt<C> for T
where
    T: RaftLogStorage<C>,
    C: RaftTypeConfig,
{
}
