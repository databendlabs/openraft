use std::ops::Range;

use openraft_macros::add_async_trait;
use openraft_macros::since;

use crate::RaftLogReader;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::errors::StorageIOResult;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::StoredMembershipOf;

/// Extension trait for [`RaftLogReader`] providing convenience methods for log access.
#[add_async_trait]
pub trait RaftLogReaderExt<C>: RaftLogReader<C>
where C: RaftTypeConfig
{
    /// Try to get a log entry.
    ///
    /// It does not return an error if the log entry at `log_index` is not found.
    async fn try_get_log_entry(&mut self, log_index: u64) -> Result<Option<EntryOf<C>>, StorageError<C>> {
        let mut res = self.try_get_log_entries(log_index..=log_index).await.sto_read_logs()?;
        Ok(res.pop())
    }

    /// Get the log id of the entry at `index`.
    async fn get_log_id(&mut self, log_index: u64) -> Result<LogIdOf<C>, StorageError<C>> {
        let entries = self.try_get_log_entries(log_index..=log_index).await.sto_read_logs()?;

        if entries.is_empty() {
            return Err(StorageError::read_log_at_index(
                log_index,
                C::err_from_string("log entry not found"),
            ));
        }

        Ok(entries[0].log_id())
    }

    /// Return the last membership entry whose index is in `range`, `[start, end)`, or `None` if
    /// there is none.
    ///
    /// It assumes `range` lies within the log, as [`RaftLogStorage::get_log_state()`] reports
    /// it, and does not check it. It reads entries backward from `end`, 64 at a time, until it
    /// finds a membership entry.
    ///
    /// To find the membership entry before a found one, search again with its index as `end`.
    /// [`StorageHelper::get_membership()`] reads the last two this way at startup.
    ///
    /// [`RaftLogStorage::get_log_state()`]: crate::storage::RaftLogStorage::get_log_state
    /// [`StorageHelper::get_membership()`]: crate::storage::StorageHelper::get_membership
    #[since(version = "0.10.3")]
    async fn last_membership_in_log(
        &mut self,
        range: Range<u64>,
    ) -> Result<Option<StoredMembershipOf<C>>, StorageError<C>> {
        let position = last_membership_position_in_log(self, range).await?;
        Ok(position.map(|entry| StoredMembershipOf::<C>::new(Some(entry.log_id), entry.payload)))
    }
}

/// Scan the log without discarding the membership entry's timestamp.
pub(crate) async fn last_membership_position_in_log<C, LR>(
    reader: &mut LR,
    range: Range<u64>,
) -> Result<Option<AtLogPositionOf<C, C::Membership>>, StorageError<C>>
where
    C: RaftTypeConfig,
    LR: RaftLogReader<C> + ?Sized,
{
    let start = range.start;
    let mut end = range.end;
    let step = 64;

    while start < end {
        let step_start = std::cmp::max(start, end.saturating_sub(step));
        let entries = reader.try_get_log_entries(step_start..end).await.sto_read_logs()?;

        if let Some(position) = entries.iter().rev().find_map(|entry| entry.membership_position()) {
            return Ok(Some(position));
        }

        end = step_start;
    }

    Ok(None)
}

impl<C, LR> RaftLogReaderExt<C> for LR
where
    C: RaftTypeConfig,
    LR: RaftLogReader<C> + ?Sized,
{
}

#[cfg(test)]
mod log_reader_ext_test;
