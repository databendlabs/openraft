use crate::RaftTypeConfig;
use crate::raft_state::IOId;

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
    pub(crate) fn update(&mut self, io_id: IOId<C>, appended: bool) -> bool {
        let last = if appended {
            &mut self.appended
        } else {
            &mut self.progress
        };
        if let Some(previous) = last
            && io_id <= *previous
        {
            return false;
        }
        *last = Some(io_id);
        true
    }

    /// Forward each changed boundary once, in I/O order, with its original append flag.
    pub(crate) fn since(&self, previous: &Self) -> impl Iterator<Item = (&IOId<C>, bool)> {
        let mut updates = [None, None];
        if self.appended != previous.appended
            && let Some(id) = &self.appended
        {
            updates[0] = Some((id, true));
        }
        if self.progress != previous.progress
            && let Some(id) = &self.progress
        {
            updates[1] = Some((id, false));
        }
        if self.progress < self.appended {
            updates.swap(0, 1);
        }
        updates.into_iter().flatten()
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

        completed.update(append.clone(), true);
        completed.update(vote.clone(), false);
        let reports: Vec<_> = completed.since(&empty).collect();
        assert_eq!(vec![(&append, true), (&vote, false)], reports);

        let forwarded = completed.clone();
        let leader = Vote::new_committed(1, 1).to_committed();
        let matching = IOId::new_log_io(leader.clone(), Some(membership_log));
        completed.update(matching.clone(), false);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&matching, false)], reports);

        let blank_log = log_id(1, 1, 1);
        let blank = IOId::new_log_io(leader, Some(blank_log));
        completed.update(blank.clone(), true);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&matching, false), (&blank, true)], reports);
    }
}
