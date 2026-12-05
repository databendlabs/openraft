use crate::RaftTypeConfig;
use crate::raft_state::IOId;
use crate::storage::IOCompletionKind;

/// Successful local I/O reported on the completion watch. Keep the last actual append even
/// when a vote or a progress update arrives before the forwarder reads the watch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct IOCompletions<C>
where C: RaftTypeConfig
{
    /// The last successful log append, including the vote under which it was written.
    pub(crate) appended: Option<IOId<C>>,
    /// The last vote write, matching-log update, or snapshot installation.
    pub(crate) progress: Option<IOId<C>>,
}

impl<C> IOCompletions<C>
where C: RaftTypeConfig
{
    pub(crate) fn update(&mut self, io_id: IOId<C>, kind: IOCompletionKind) -> bool {
        let last = match kind {
            IOCompletionKind::LogAppend => &mut self.appended,
            IOCompletionKind::Progress => &mut self.progress,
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
        let append = Self::changed(&self.appended, &previous.appended, IOCompletionKind::LogAppend);
        let progress = Self::changed(&self.progress, &previous.progress, IOCompletionKind::Progress);
        let updates = if self.progress < self.appended {
            [progress, append]
        } else {
            [append, progress]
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
    use crate::storage::IOCompletionKind::LogAppend;
    use crate::storage::IOCompletionKind::Progress;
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

        completed.update(append.clone(), LogAppend);
        completed.update(vote.clone(), Progress);
        let reports: Vec<_> = completed.since(&empty).collect();
        assert_eq!(vec![(&append, LogAppend), (&vote, Progress)], reports);

        let forwarded = completed.clone();
        let leader = Vote::new_committed(1, 1).to_committed();
        let matching = IOId::new_log_io(leader.clone(), Some(membership_log));
        completed.update(matching.clone(), Progress);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&matching, Progress)], reports);

        let blank_log = log_id(1, 1, 1);
        let blank = IOId::new_log_io(leader, Some(blank_log));
        completed.update(blank.clone(), LogAppend);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&matching, Progress), (&blank, LogAppend)], reports);

        completed.update(blank.clone(), Progress);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&blank, LogAppend), (&blank, Progress)], reports);
    }
}
