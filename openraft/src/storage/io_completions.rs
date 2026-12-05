use crate::RaftTypeConfig;
use crate::raft_state::IOId;
use crate::storage::IOCompletionKind;
use crate::storage::IOCompletionKind::AppendEntries;
use crate::storage::IOCompletionKind::UpdateIOProgress;

/// The latest successful [`Notification::LocalIO`] reports for [`RaftCore`](crate::core::RaftCore).
///
/// The completion watch keeps only its latest value. Node 1 can flush membership log
/// `(term 0, node 1, index 0)` and then save its term-1 vote before the forwarder reads the watch.
/// Keeping both [`IOId`]s lets RaftCore record [`Stage::Persisted`] for the entry and advance
/// its flushed I/O to the saved vote, in that order. Each field is `None` until its first report.
///
/// [`Notification::LocalIO`]: crate::core::notification::Notification::LocalIO
/// [`Stage::Persisted`]: crate::core::stage::Stage::Persisted
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct IOCompletions<C>
where C: RaftTypeConfig
{
    /// The [`IOId`] of the latest [`AppendEntries`](crate::engine::Command::AppendEntries)
    /// batch that storage confirmed through [`IOFlushed::io_completed`]. It holds the leader's
    /// committed vote and the last log ID in the batch.
    ///
    /// [`IOFlushed::io_completed`]: crate::storage::IOFlushed::io_completed
    pub(crate) append_entries: Option<IOId<C>>,
    /// The latest [`IOId`] reported without appending log entries. [`SaveVote`] reports the
    /// saved vote. [`UpdateIOProgress`] confirms the existing log under the leader's vote.
    /// [`InstallFullSnapshot`] reports the installing leader's vote and the snapshot's last log ID.
    ///
    /// [`SaveVote`]: crate::engine::Command::SaveVote
    /// [`UpdateIOProgress`]: crate::engine::Command::UpdateIOProgress
    /// [`InstallFullSnapshot`]: crate::core::sm::Command::InstallFullSnapshot
    pub(crate) update_io_progress: Option<IOId<C>>,
}

impl<C> IOCompletions<C>
where C: RaftTypeConfig
{
    pub(crate) fn update(&mut self, io_id: IOId<C>, kind: IOCompletionKind) -> bool {
        let last = match kind {
            AppendEntries => &mut self.append_entries,
            UpdateIOProgress => &mut self.update_io_progress,
        };
        if let Some(previous) = last
            && io_id <= *previous
        {
            return false;
        }
        *last = Some(io_id);
        true
    }

    /// Yield each changed boundary in I/O order, with the log append first on a tie.
    pub(crate) fn since(&self, previous: &Self) -> impl Iterator<Item = (&IOId<C>, IOCompletionKind)> {
        let append_entries = Self::changed(&self.append_entries, &previous.append_entries, AppendEntries);
        let update_io_progress =
            Self::changed(&self.update_io_progress, &previous.update_io_progress, UpdateIOProgress);
        let updates = if self.update_io_progress < self.append_entries {
            [update_io_progress, append_entries]
        } else {
            [append_entries, update_io_progress]
        };
        updates.into_iter().flatten()
    }

    fn changed<'a>(
        current: &'a Option<IOId<C>>,
        previous: &Option<IOId<C>>,
        kind: IOCompletionKind,
    ) -> Option<(&'a IOId<C>, IOCompletionKind)> {
        if current == previous {
            return None;
        }
        let io_id = current.as_ref()?;
        Some((io_id, kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vote;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::vote::raft_vote::RaftVoteExt;

    #[test]
    fn coalesced_completions_preserve_append_and_progress() {
        let empty = IOCompletions::<UTConfig>::default();
        let mut completed = empty.clone();
        let membership_log = log_id(0, 1, 0);
        let bootstrap = Vote::new_committed(0, 1).to_committed();
        let append = IOId::new_log_io(bootstrap, Some(membership_log));
        let candidate_vote = Vote::new(1, 1);
        let vote = IOId::new(&candidate_vote);

        completed.update(append.clone(), AppendEntries);
        completed.update(vote.clone(), UpdateIOProgress);
        let reports: Vec<_> = completed.since(&empty).collect();
        assert_eq!(vec![(&append, AppendEntries), (&vote, UpdateIOProgress)], reports);

        let forwarded = completed.clone();
        let leader = Vote::new_committed(1, 1).to_committed();
        let matching = IOId::new_log_io(leader.clone(), Some(membership_log));
        completed.update(matching.clone(), UpdateIOProgress);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&matching, UpdateIOProgress)], reports);

        let blank_log = log_id(1, 1, 1);
        let blank = IOId::new_log_io(leader, Some(blank_log));
        completed.update(blank.clone(), AppendEntries);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&matching, UpdateIOProgress), (&blank, AppendEntries)], reports);

        completed.update(blank.clone(), UpdateIOProgress);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&blank, AppendEntries), (&blank, UpdateIOProgress)], reports);
    }
}
