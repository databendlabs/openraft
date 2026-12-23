use crate::RaftTypeConfig;
use crate::raft_state::IOId;
use crate::storage::IOCompletionKind;
use crate::storage::IOCompletionKind::AppendEntries;

/// The latest successful I/O completions, as RaftCore reads them from the completion watch.
///
/// The completion watch keeps only its latest value. Node 1 can flush membership log
/// `(term 0, node 1, index 0)` and then save its term-1 vote before RaftCore reads the watch.
/// Keeping both [`IOId`]s lets RaftCore record [`Stage::Persisted`] for the entry and advance
/// its flushed I/O to the saved vote from the same read. Each field is `None` until its
/// first report.
///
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vote;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::storage::IOCompletionKind::UpdateIOProgress;
    use crate::vote::raft_vote::RaftVoteExt;

    #[test]
    fn coalesced_completions_preserve_append_and_progress() {
        let mut completed = IOCompletions::<UTConfig>::default();
        let membership_log = log_id(0, 1, 0);
        let bootstrap = Vote::new_committed(0, 1).to_committed();
        let append = IOId::new_log_io(bootstrap, Some(membership_log));
        let candidate_vote = Vote::new(1, 1);
        let vote = IOId::new(&candidate_vote);

        completed.update(append.clone(), AppendEntries);
        completed.update(vote.clone(), UpdateIOProgress);
        let expected = IOCompletions {
            flushed_io_id: Some(vote),
            last_append_io_id: Some(append.clone()),
        };
        assert_eq!(expected, completed);

        let leader = Vote::new_committed(1, 1).to_committed();
        let matching = IOId::new_log_io(leader.clone(), Some(membership_log));
        completed.update(matching.clone(), UpdateIOProgress);
        let expected = IOCompletions {
            flushed_io_id: Some(matching),
            last_append_io_id: Some(append),
        };
        assert_eq!(expected, completed);

        let blank_log = log_id(1, 1, 1);
        let blank = IOId::new_log_io(leader, Some(blank_log));
        completed.update(blank.clone(), AppendEntries);
        let expected = IOCompletions {
            flushed_io_id: Some(blank.clone()),
            last_append_io_id: Some(blank.clone()),
        };
        assert_eq!(expected, completed);

        let changed = completed.update(blank, UpdateIOProgress);
        assert!(!changed);
        assert_eq!(expected, completed);
    }

    #[test]
    fn repeated_append_completion_changes_nothing() {
        let mut completed = IOCompletions::<UTConfig>::default();
        let leader = Vote::new_committed(1, 1).to_committed();
        let append = IOId::new_log_io(leader, Some(log_id(1, 1, 1)));

        assert!(completed.update(append.clone(), AppendEntries));
        assert!(!completed.update(append, AppendEntries));
    }

    #[test]
    fn late_append_is_kept_after_a_newer_vote() {
        let mut completed = IOCompletions::<UTConfig>::default();
        let candidate_vote = Vote::new(1, 1);
        let vote = IOId::new(&candidate_vote);
        completed.update(vote.clone(), UpdateIOProgress);

        let membership_log = log_id(0, 1, 0);
        let bootstrap = Vote::new_committed(0, 1).to_committed();
        let append = IOId::new_log_io(bootstrap, Some(membership_log));
        let changed = completed.update(append.clone(), AppendEntries);
        assert!(changed);
        let expected = IOCompletions {
            flushed_io_id: Some(vote),
            last_append_io_id: Some(append),
        };
        assert_eq!(expected, completed);
    }
}
