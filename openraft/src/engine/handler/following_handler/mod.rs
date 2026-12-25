use std::sync::Arc;

use display_more::DisplayOptionExt;
use display_more::DisplaySliceExt;

use crate::RaftState;
use crate::RaftTypeConfig;
use crate::batch::Batch;
use crate::core::sm;
use crate::engine::Command;
use crate::engine::Condition;
use crate::engine::EngineConfig;
use crate::engine::EngineOutput;
use crate::engine::handler::log_handler::LogHandler;
use crate::engine::handler::server_state_handler::ServerStateHandler;
use crate::engine::handler::snapshot_handler::SnapshotHandler;
use crate::errors::ConflictingLogId;
use crate::errors::RejectAppendEntries;
use crate::log_id::option_raft_log_id_ext::OptionRaftLogIdExt;
use crate::raft::ConflictHint;
use crate::raft_state::IOId;
use crate::raft_state::LogStateReader;
use crate::raft_state::io_state::log_io_id::LogIOId;
use crate::storage::RaftStateMachine;
use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::CommittedVoteOf;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::SmSnapshotOf;
use crate::type_config::alias::StoredMembershipOf;
#[cfg(debug_assertions)]
use crate::type_config::alias::TimestampOf;
use crate::vote::raft_vote::RaftVoteExt;

#[cfg(test)]
mod append_entries_test;
#[cfg(test)]
mod do_append_entries_test;
#[cfg(test)]
mod install_snapshot_test;
#[cfg(test)]
mod truncate_logs_test;
#[cfg(test)]
mod update_committed_membership_test;

/// Include the committed anchor and at most seven recent leader boundaries.
const MAX_CONFLICT_HINT_LOG_IDS: usize = 8;

/// Receive replication request and deal with them.
///
/// It mainly implements the logic of a follower/learner
pub(crate) struct FollowingHandler<'x, C, SM = ()>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    /// The Leader this Acceptor (Follower/Leaner) currently following.
    pub(crate) leader_vote: CommittedVoteOf<C>,

    pub(crate) config: &'x mut EngineConfig<C>,
    pub(crate) state: &'x mut RaftState<C>,
    pub(crate) output: &'x mut EngineOutput<C, SM>,
}

impl<C, SM> FollowingHandler<'_, C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    /// Append entries to follower/learner.
    ///
    /// Also clean conflicting entries and update membership state.
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) fn append_entries(&mut self, prev_log_id: Option<LogIdOf<C>>, mut entries: Vec<EntryOf<C>>) {
        tracing::debug!(
            "{}: local last_log_id: {}, request: prev_log_id: {}, entries: {}",
            func_name!(),
            self.state.last_log_id().display(),
            prev_log_id.display(),
            entries.display(),
        );

        if let Some(first_ent) = entries.first() {
            debug_assert!(first_ent.index() == prev_log_id.next_index());
        }

        #[cfg(debug_assertions)]
        Self::assert_ascending_timestamps(&entries);

        // The last entry may be unstamped. Observe the whole batch, including entries this node
        // already holds.
        for entry in &entries {
            self.state.observe_timestamp(&entry.timestamp);
        }

        let last_log_id = entries.last().map(|ent| ent.log_id());
        let last_log_id = std::cmp::max(prev_log_id, last_log_id);

        let prev_accepted = self.state.accept_log_io(IOId::new_log_io(self.leader_vote.clone(), last_log_id.clone()));

        let l = entries.len();
        let since = self.state.first_conflicting_index(&entries);
        if since < l {
            // Before appending, if an entry overrides a conflicting one,
            // the entries after it has to be deleted first.
            // Raft requires log ids are in total order by (term,index).
            // Otherwise, the log id with max index makes the committed entry invisible in election.
            self.truncate_logs(entries[since].index());

            let entries = entries.split_off(since);
            self.do_append_entries(entries);
        } else {
            // No actual IO is needed, but just need to update I/O state,
            // after all preceding IO flushed.

            let to_submit = IOId::new_log_io(self.leader_vote.clone(), last_log_id);

            if Some(&to_submit) <= prev_accepted.as_ref() {
                // No io state to update.
                return;
            }

            let condition = prev_accepted.map(|x| Condition::IOFlushed { io_id: x });

            self.output.push_command(Command::UpdateIOProgress {
                when: condition,
                io_id: to_submit,
            });
        }
    }

    /// Reject decreasing timestamps between adjacent stamped entries in debug builds.
    #[cfg(debug_assertions)]
    fn assert_ascending_timestamps(entries: &[EntryOf<C>]) {
        let unset = TimestampOf::<C>::default();
        for pair in entries.windows(2) {
            let prev = &pair[0].timestamp;
            let timestamp = &pair[1].timestamp;
            if *prev == unset || *timestamp == unset {
                continue;
            }
            assert!(
                timestamp >= prev,
                "received entry {} has timestamp {timestamp}, less than {prev} of the entry before it",
                pair[1].log_id()
            );
        }
    }

    /// Ensures the log to replicate is consecutive to the local log.
    ///
    /// If not, truncate the local log and return an error.
    pub(crate) fn ensure_log_consecutive(
        &mut self,
        prev_log_id: Option<&LogIdOf<C>>,
    ) -> Result<(), RejectAppendEntries<C>> {
        if let Some(prev) = prev_log_id
            && !self.state.has_log_id(prev)
        {
            let local = self.state.get_log_id(prev.index());
            tracing::debug!("prev_log_id mismatch, local: {}", local.display());

            self.truncate_logs(prev.index());
            return Err(RejectAppendEntries::ConflictingLogId(ConflictingLogId {
                local,
                expect: prev.clone(),
            }));
        }

        // else `prev_log_id.is_none()` means replicating logs from the very beginning.

        Ok(())
    }

    /// Sample the local log into a [`ConflictHint`] for a leader whose AppendEntries conflicted.
    ///
    /// The hint holds the committed log ID when known, followed by the last log ID of each leader
    /// run that ends after it. Runs are dropped oldest first to keep at most
    /// `MAX_CONFLICT_HINT_LOG_IDS` samples. The last sample is the tail. Call it after truncating
    /// the conflicting suffix. The sampled entries may not be flushed yet.
    pub(crate) fn conflict_hint(&self) -> ConflictHint<C> {
        let committed_log_id = self.state.local_committed().cloned();
        let committed_next = committed_log_id.next_index();

        // Sample leader boundaries after the committed position, at most the most recent ones.
        let boundaries = self.state.log_ids.key_log_ids();
        let committed_end = boundaries.partition_point(|id| id.index() < committed_next);
        let recent_start = boundaries.len().saturating_sub(MAX_CONFLICT_HINT_LOG_IDS - 1);
        let start = std::cmp::max(committed_end, recent_start);

        let mut log_ids = Vec::with_capacity(MAX_CONFLICT_HINT_LOG_IDS);
        log_ids.extend(committed_log_id);
        log_ids.extend_from_slice(&boundaries[start..]);

        ConflictHint::new(log_ids)
    }

    /// Follower/Learner appends `entries[since..]`.
    ///
    /// It assumes:
    /// - Previous entries all match the leader's.
    /// - conflicting entries are deleted.
    ///
    /// Membership config changes are also detected and applied here.
    #[tracing::instrument(level = "debug", skip(self, entries))]
    pub(crate) fn do_append_entries(&mut self, entries: Vec<EntryOf<C>>) {
        debug_assert!(!entries.is_empty());
        debug_assert_eq!(entries[0].index(), self.state.log_ids.last().next_index(),);
        debug_assert!(Some(entries[0].ref_log_id()) > self.state.log_ids.last_ref());

        self.state.extend_log_ids(entries.iter().map(|ent| ent.ref_log_id()));
        self.append_membership(entries.iter());

        self.output.push_command(Command::AppendEntries {
            // A follower should always use the node's vote.
            committed_vote: self.leader_vote.clone(),
            entries: Batch::of(entries),
        });
    }

    /// Delete log entries since log index `since`, inclusive, when the log at `since` is found
    /// conflict with the leader.
    ///
    /// And revert effective membership to the last committed if it is from the conflicting logs.
    #[tracing::instrument(level = "debug", skip(self))]
    fn truncate_logs(&mut self, since: u64) {
        tracing::debug!("truncate logs since index {}", since);

        debug_assert!(since >= self.state.last_purged_log_id().next_index());

        if self.state.get_log_id(since).is_none() {
            tracing::debug!("skip truncating absent log at index {}", since);
            return;
        }

        let after = self.state.prev_log_id(since);

        self.state.log_ids.truncate(since);
        self.output.push_command(Command::TruncateLog { after });

        let changed = self.state.membership_state.truncate(since);
        if let Some(_c) = changed {
            self.server_state_handler().update_server_state_if_changed();
        }
    }

    /// Append membership log if membership config entries are found, after appending entries to
    /// log.
    fn append_membership<'a>(&mut self, entries: impl DoubleEndedIterator<Item = &'a EntryOf<C>>) {
        let memberships = Self::last_two_memberships(entries);
        if memberships.is_empty() {
            return;
        }

        // Update membership state with the last 2 membership configs found in new log entries.
        // Other membership log can be just ignored.
        for (i, m) in memberships.into_iter().enumerate() {
            tracing::debug!("apply membership config #{} from leader: {}", i, m);
            self.state.membership_state.append(Arc::new(m));
        }

        tracing::debug!("membership state updated: {}", self.state.membership_state);

        self.server_state_handler().update_server_state_if_changed();
    }

    /// Install the snapshot's last membership, using the default membership if absent.
    ///
    /// The last log position determines whether the snapshot covers the local effective membership.
    #[tracing::instrument(level = "debug", skip_all)]
    fn membership_install_snapshot(
        &mut self,
        last_log: &AtLogPositionOf<C, ()>,
        last_membership: Option<&AtLogPositionOf<C, C::Membership>>,
    ) {
        let membership = last_membership
            .map(|position| StoredMembershipOf::<C>::new(Some(position.log_id()), position.payload.clone()))
            .unwrap_or_default();
        tracing::debug!("install membership from snapshot: {}", membership);

        self.state.membership_state.install_membership_snapshot(Arc::new(membership), last_log.index());

        self.server_state_handler().update_server_state_if_changed();
    }

    /// Installs a full snapshot on a follower or learner node.
    ///
    /// Refer to [`snapshot_replication`](crate::docs::protocol::replication::snapshot_replication)
    /// for the reason the following workflow is needed.
    ///
    /// A snapshot that the local committed prefix already covers can advance log I/O progress
    /// for the current leader.
    ///
    /// It returns the condition about when the snapshot is installed and can proceed with the
    /// commands that depend on the state of the snapshot.
    ///
    /// It returns an `Option<Condition<C>>` indicating the next action:
    /// - `Some(Condition::Snapshot { log_id })` if the snapshot will be installed. Further commands
    ///   that depend on the snapshot state should use this condition so that these commands block
    ///   until the condition is satisfied (`RaftCore` receives a `Notification`).
    /// - `Some(Condition::IOFlushed { .. })` if this node has already committed the logs up to the
    ///   snapshot, so it does not install it. Its committed logs may not be flushed yet, and the
    ///   reply to the leader must wait until they are, see below.
    /// - Otherwise `None` if the snapshot will not be installed (e.g., if it is not newer than the
    ///   current state).
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) fn install_full_snapshot(&mut self, snapshot: SmSnapshotOf<C, SM>) -> Option<Condition<C>> {
        let meta = &snapshot.meta;
        tracing::info!("install full snapshot, meta: {:?}", meta);

        let snap_last_log = meta.last_log();
        let snap_last_log_id = snap_last_log.map(|position| &position.log_id);

        if snap_last_log_id <= self.state.local_committed() {
            tracing::info!(
                "No need to install snapshot; snapshot last_log_id({}) <= committed({})",
                snap_last_log_id.display(),
                self.state.local_committed().display()
            );
            let last = snap_last_log_id?.clone();
            let io_id = IOId::new_log_io(self.leader_vote.clone(), Some(last));
            let previous = self.state.accept_log_io(io_id.clone());

            // The committed prefix already matches the leader. Advance its I/O marker after
            // the preceding I/O has flushed, including SaveVote on a leader change.
            if Some(&io_id) > previous.as_ref() {
                let when = previous.map(|io_id| Condition::IOFlushed { io_id });
                self.output.push_command(Command::UpdateIOProgress {
                    when,
                    io_id: io_id.clone(),
                });
            }
            return Some(Condition::IOFlushed { io_id });
        }

        let snap_last_log = snap_last_log?;
        let snap_last_log_id = snap_last_log.log_id();

        // A snapshot never contains a log id beyond its leader's vote: such a pair cannot be
        // produced by a protocol-following cluster and would corrupt the log id order.
        assert!(
            snap_last_log_id.committed_leader_id() <= &self.leader_vote.committed_leader_id(),
            "snapshot last log id {} can not be owned by the installing leader with vote {}: \
             a snapshot never contains a log id beyond its leader's vote; \
             the snapshot or the vote is corrupted, e.g., the snapshot was built by a previous incarnation of the cluster",
            snap_last_log_id,
            self.leader_vote,
        );

        // The snapshot is greater than local committed (checked above), so it must also be at a
        // strictly greater index. An equal index means two different committed entries occupy the
        // same slot; a smaller index contradicts a committed suffix.
        if let Some(committed) = self.state.local_committed() {
            assert!(
                snap_last_log_id.index() > committed.index(),
                "snapshot last log id {} is greater than the locally committed log id {} but not at a greater index: \
                 the snapshot contradicts locally committed logs; \
                 the snapshot or the local store is corrupted",
                snap_last_log_id,
                committed,
            );
        }

        // 1. Truncate all logs if conflict.
        // 2. Install snapshot.
        // 3. Purge logs the snapshot covers.

        let mut snap_handler = self.snapshot_handler();
        let updated = snap_handler.update_snapshot(meta.clone());
        if !updated {
            return None;
        }

        let local = self.state.get_log_id(snap_last_log_id.index());
        if let Some(local) = local
            && local != snap_last_log_id
        {
            // Conflict: delete every log that is not known to be committed.
            //
            // The committed membership entry can lie after the local committed log ID. A leader
            // proposes a membership entry only after its previous membership entry is committed.
            // So when this follower receives the next membership entry,
            // `MembershipState::append()` marks the previous membership entry committed, although
            // the leader may not yet have sent this follower a committed log ID that includes
            // that previous entry. A restarted node reaches the same state when it reads its log
            // back: `StorageHelper::get_membership()` takes the second-to-last membership entry
            // as committed, while the local committed log ID comes from the applied log ID.
            //
            // A committed entry matches the log of every later leader, so the conflicting entry
            // lies after the committed membership entry. Truncate only after both, because
            // `MembershipState::truncate()` must never remove the committed membership.
            let committed_next = std::cmp::max(
                self.state.local_committed().next_index(),
                self.state.membership_state.committed().log_id().next_index(),
            );
            self.truncate_logs(committed_next);
        }

        let log_io_id = LogIOId::new(self.leader_vote.to_committed(), Some(snap_last_log_id.clone()));
        self.state.accept_log_io(log_io_id.to_io_id());

        self.state.apply_progress_mut().accept(snap_last_log_id.clone());
        self.state.snapshot_progress_mut().accept(snap_last_log_id.clone());

        self.membership_install_snapshot(snap_last_log, meta.last_membership());

        self.output.push_command(Command::from(sm::Command::install_full_snapshot(snapshot, log_io_id)));

        self.state.purge_upto = Some(snap_last_log_id.clone());
        self.log_handler().purge_log();

        Some(Condition::Snapshot {
            log_id: snap_last_log_id,
        })
    }

    /// Find the last 2 membership entries in a list of entries.
    ///
    /// A follower/learner reverts the effective membership to the previous one
    /// when conflicting logs are found.
    fn last_two_memberships<'a>(
        entries: impl DoubleEndedIterator<Item = &'a EntryOf<C>>,
    ) -> Vec<StoredMembershipOf<C>> {
        let mut memberships = vec![];

        // Find the last 2 membership config entries: the committed and the effective.
        for ent in entries.rev() {
            if let Some(m) = ent.get_membership() {
                memberships.insert(0, StoredMembershipOf::<C>::new(Some(ent.log_id()), m));
                if memberships.len() == 2 {
                    break;
                }
            }
        }

        memberships
    }

    fn log_handler(&mut self) -> LogHandler<'_, C, SM> {
        LogHandler::new(self.config, self.state, self.output)
    }

    fn snapshot_handler(&mut self) -> SnapshotHandler<'_, '_, C, SM> {
        SnapshotHandler::new(self.state, self.output)
    }

    fn server_state_handler(&mut self) -> ServerStateHandler<'_, C> {
        ServerStateHandler::new(&self.config.id, self.state)
    }
}
