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
    /// The latest [`IOId`] across log appends, saved votes, matching-log updates, and snapshot
    /// installations. RaftCore advances its flushed I/O position to this ID.
    pub(crate) flushed_io_id: Option<IOId<C>>,
    /// The [`IOId`] of the latest [`AppendEntries`](crate::engine::Command::AppendEntries)
    /// batch that storage confirmed through [`IOFlushed::io_completed`]. It holds the leader's
    /// committed vote and the last log ID in the batch. It is always at or below
    /// [`Self::flushed_io_id`] in I/O order.
    ///
    /// [`IOFlushed::io_completed`]: crate::storage::IOFlushed::io_completed
    pub(crate) last_append_io_id: Option<IOId<C>>,
}

impl<C> IOCompletions<C>
where C: RaftTypeConfig
{
    pub(crate) fn update(&mut self, io_id: IOId<C>, kind: IOCompletionKind) -> bool {
        let reported = Some(&io_id);
        let flushed_advanced = self.flushed_io_id.as_ref() < reported;
        let append_advanced = kind == AppendEntries && self.last_append_io_id.as_ref() < reported;

        if append_advanced {
            self.last_append_io_id = Some(io_id.clone());
        }
        if flushed_advanced {
            self.flushed_io_id = Some(io_id);
        }
        append_advanced || flushed_advanced
    }

    /// Yield the new append first, then any newer flushed I/O. One append report covers both
    /// fields when their IDs are equal.
    pub(crate) fn since(&self, previous: &Self) -> impl Iterator<Item = (&IOId<C>, IOCompletionKind)> {
        let append = Self::changed(&self.last_append_io_id, &previous.last_append_io_id, AppendEntries);
        let progress = if self.flushed_io_id == self.last_append_io_id {
            None
        } else {
            Self::changed(&self.flushed_io_id, &previous.flushed_io_id, UpdateIOProgress)
        };
        [append, progress].into_iter().flatten()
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
        assert_eq!(vec![(&blank, AppendEntries)], reports);

        let changed = completed.update(blank.clone(), UpdateIOProgress);
        assert!(!changed);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&blank, AppendEntries)], reports);
    }

    #[test]
    fn late_append_is_forwarded_after_a_newer_vote() {
        let mut completed = IOCompletions::<UTConfig>::default();
        let candidate_vote = Vote::new(1, 1);
        let vote = IOId::new(&candidate_vote);
        completed.update(vote.clone(), UpdateIOProgress);
        let forwarded = completed.clone();

        let membership_log = log_id(0, 1, 0);
        let bootstrap = Vote::new_committed(0, 1).to_committed();
        let append = IOId::new_log_io(bootstrap, Some(membership_log));
        let changed = completed.update(append.clone(), AppendEntries);
        assert!(changed);
        let expected = IOCompletions {
            flushed_io_id: Some(vote),
            last_append_io_id: Some(append.clone()),
        };
        assert_eq!(expected, completed);
        let reports: Vec<_> = completed.since(&forwarded).collect();
        assert_eq!(vec![(&append, AppendEntries)], reports);
    }
}
