use std::cmp::Ordering;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use display_more::DisplayOptionExt;
use openraft_macros::since;
use validit::Valid;

use crate::LogIdOptionExt;
use crate::RaftLogReader;
use crate::RaftSnapshotBuilder;
use crate::RaftState;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::base::shared_id_generator::SharedIdGenerator;
use crate::engine::LogIdList;
use crate::errors::StorageIOResult;
use crate::raft_state::IOState;
use crate::storage::AppliedState;
use crate::storage::RaftLogStorage;
use crate::storage::RaftStateMachine;
use crate::storage::log_reader_ext::RaftLogReaderExt;
use crate::storage::log_reader_ext::last_membership_position_in_log;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::CommittedLeaderIdOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::MembershipStateOf;
use crate::type_config::alias::SmSnapshotOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::type_config::alias::VoteOf;
use crate::utime::Leased;
use crate::vote::RaftLeaderId;
use crate::vote::RaftVote;
use crate::vote::raft_vote::RaftVoteExt;

/// StorageHelper provides additional methods to access a [`RaftLogStorage`] and
/// [`RaftStateMachine`] implementation.
pub struct StorageHelper<'a, C, LS, SM>
where
    C: RaftTypeConfig,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
{
    pub(crate) log_store: &'a mut LS,
    pub(crate) state_machine: &'a mut SM,

    id: Option<C::NodeId>,
    id_str: String,

    _p: PhantomData<C>,
}

impl<'a, C, LS, SM> StorageHelper<'a, C, LS, SM>
where
    C: RaftTypeConfig,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
{
    /// Creates a new `StorageHelper` that provides additional functions based on the underlying
    ///  [`RaftLogStorage`] and [`RaftStateMachine`] implementation.
    ///
    /// The new helper has no node ID. Membership inspection, such as [`Self::get_membership`] and
    /// [`Self::last_membership_in_log`], works without one. [`Self::get_initial_state`] needs it
    /// to build a default vote, so set it with [`Self::with_id`] before recovering the initial
    /// state.
    pub fn new(sto: &'a mut LS, sm: &'a mut SM) -> Self {
        Self {
            log_store: sto,
            state_machine: sm,
            id: None,
            id_str: "xx".to_string(),
            _p: Default::default(),
        }
    }

    /// Set the ID of this node.
    ///
    /// [`Self::get_initial_state`] uses the ID to build a default vote on first start.
    #[since(version = "0.10.0")]
    pub fn with_id(mut self, id: C::NodeId) -> Self {
        self.id_str = id.to_string();
        self.id = Some(id);
        self
    }

    /// Get Raft's state information from storage.
    ///
    /// When the Raft node is first started, it will call this interface to fetch the last known
    /// state from stable storage.
    ///
    /// [`Raft::new`](crate::Raft::new) and [`Raft::build`](crate::Raft::build) set the node ID
    /// before calling this. A direct caller builds the helper the same way:
    ///
    /// ```ignore
    /// let state = StorageHelper::new(&mut log_store, &mut state_machine)
    ///     .with_id(node_id)
    ///     .get_initial_state()
    ///     .await?;
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a storage error if the saved vote does not cover the snapshot, applied state,
    /// or committed logs to replay.
    ///
    /// # Panics
    ///
    /// Panics if a default vote is needed and no node ID was set with [`Self::with_id`].
    #[since(version = "0.10.3", change = "rejects a saved vote behind state to recover")]
    pub async fn get_initial_state(&mut self) -> Result<RaftState<C>, StorageError<C>> {
        let saved_vote = self.log_store.get_log_reader().await.read_vote().await.sto_read_vote()?;

        let mut committed = self.log_store.read_committed().await.sto_read_logs()?;

        let st = self.log_store.get_log_state().await.sto_read_logs()?;
        let mut last_purged_log_id = st.last_purged_log_id;
        let mut last_log_id = st.last_log_id;

        let applied = self.state_machine.applied_state().await.sto_read_sm()?;
        let last_applied = applied.last_applied.map(|entry| entry.log_id);

        tracing::info!(
            "get_initial_state: vote: {}, last_purged_log_id: {}, last_applied: {}, committed: {}, last_log_id: {}",
            saved_vote.display(),
            last_purged_log_id.display(),
            last_applied.display(),
            committed.display(),
            last_log_id.display()
        );

        // The stored log range is `(last_purged_log_id, last_log_id]`: an inversion means the
        // log store is corrupted, e.g., by a snapshot inconsistent with the local logs.
        if last_log_id < last_purged_log_id {
            let err = C::err_from_string(format!(
                "inverted log order in log store: last_log_id({}) < last_purged_log_id({}); the log store is corrupted",
                last_log_id.display(),
                last_purged_log_id.display(),
            ));
            return Err(StorageError::read_logs(err));
        }

        let snapshot = self.state_machine.get_current_snapshot().await.sto_read_snapshot(None)?;
        let snapshot_last_log_id = snapshot.as_ref().and_then(|s| s.meta.last_log_id());

        // The installing leader's vote flushes before snapshot installation, and the vote for
        // appended logs flushes before they can be applied. Check both sources of applied state
        // (and the replay endpoint) before changing either store.
        let required_log_id = last_applied.as_ref().max(snapshot_last_log_id).max(committed.as_ref());
        Self::validate_saved_vote(saved_vote.as_ref(), required_log_id)?;

        // After a process crash, `read_vote()` may return a vote that `save_vote()` wrote but had
        // not made durable: the OS page cache outlives the process. The engine starts with this
        // vote counted as flushed and answers a re-sent vote request for it at once, so save it
        // again first. Otherwise a power loss after the restart could drop a vote this node
        // granted, and it could then grant the same term to another candidate.
        //
        // Log entries read back may likewise be only in the page cache, and a follower acknowledges
        // entries it already holds without writing them. Vote and log writes must reach disk in
        // order, so once this vote is durable, every entry written before it is durable as well.
        if let Some(saved_vote) = &saved_vote {
            self.log_store.save_vote(saved_vote).await.sto_write_vote()?;
        }
        let vote = saved_vote.unwrap_or_else(|| VoteOf::<C>::new_with_default_term(self.id.clone().unwrap()));

        // For transient state machines: install persistent snapshot to restore state efficiently.
        self.restore_from_snapshot(snapshot, last_applied.as_ref()).await?;
        let applied = self.state_machine.applied_state().await.sto_read_sm()?;
        let mut last_applied = applied.last_applied.map(|entry| entry.log_id);

        // The state machine must have applied every purged log: this node keeps no other copy of
        // them, so neither re-applying logs nor rebuilding the snapshot can bring them back.
        if last_applied < last_purged_log_id {
            let start = last_applied.next_index();
            let err = C::err_from_string(format!(
                "state machine is behind the purged logs: last_applied({}) < last_purged_log_id({}); logs from index {} are lost on this node",
                last_applied.display(),
                last_purged_log_id.display(),
                start,
            ));
            return Err(StorageError::read_log_at_index(start, err));
        }

        // Reject a contradictory replay boundary before making any changes to the log.
        if last_applied < committed && committed.next_index() <= last_applied.next_index() {
            let err = C::err_from_string(format!(
                "inverted log order: committed({}) is greater than last_applied({}) but not at a greater index; the store is corrupted",
                committed.display(),
                last_applied.display(),
            ));
            return Err(StorageError::read_logs(err));
        }

        // Reconcile the log store `(last_purged_log_id, last_log_id]` with `last_applied` before
        // re-applying committed logs or discovering membership, similarly to installing a snapshot.
        //
        // Because log storage and state machine storage are separate, and `truncate_after` /
        // `purge` need not be durable, a crash can leave the log store shorter than `last_applied`
        // or still holding a conflicting uncommitted tail. Remove incompatible logs to form
        // a consistent view without relying on the optional `committed` pointer.
        self.reconcile_log_with_applied(&last_applied, &mut last_purged_log_id, &mut last_log_id).await?;

        // `committed < last_applied` is possible: `save_committed` is optional and may lag behind
        // an applied snapshot or be unimplemented.
        if committed < last_applied {
            committed = last_applied.clone();
        }

        // Re-apply log entries to recover SM to latest state.
        // For transient state machines, this re-applies logs from snapshot position to committed.
        if last_applied < committed {
            let start = last_applied.next_index();
            let end = committed.next_index();

            tracing::info!(
                "Re-applying committed logs to restore state machine to latest state: start: {}, end: {}",
                start,
                end
            );

            self.reapply_committed(start, end).await?;

            last_applied = committed.clone();
        }

        let applied = self.state_machine.applied_state().await.sto_read_sm()?;
        let mem_state = self.membership_from_applied(&applied).await?;
        let applied_timestamp = applied.last_applied.map(|entry| entry.timestamp).unwrap_or_default();

        tracing::info!(
            "load key log ids from ({},{}]",
            last_purged_log_id.display(),
            last_log_id.display()
        );

        let log_id_list = self.get_key_log_ids(last_purged_log_id.clone(), last_log_id.clone()).await?;

        let snapshot = self.state_machine.get_current_snapshot().await.sto_read_snapshot(None)?;

        // Replication sends purged logs as a snapshot, so the snapshot must cover them. It does
        // not when it was never persisted, or when the hole purge above went past it. Rebuild it
        // from the state machine, which has applied every purged log.
        let snapshot_last_log_id = snapshot.as_ref().and_then(|s| s.meta.last_log_id().cloned());
        let snapshot = if snapshot_last_log_id < last_purged_log_id {
            let mut b = self.state_machine.try_create_snapshot_builder(true).await.unwrap();
            let s = b.build_snapshot().await.sto_write_snapshot(None)?;
            Some(s)
        } else {
            snapshot
        };
        let snapshot_meta = snapshot.map(|x| x.meta).unwrap_or_default();

        let io_state = IOState::new(
            &self.id_str,
            &vote,
            last_applied.clone(),
            snapshot_meta.last_log_id().cloned(),
            last_purged_log_id.clone(),
        );

        let now = C::now();

        Ok(RaftState {
            // Storage does not keep the lease of the vote: `Engine::startup()` renews it when the
            // vote is committed.
            vote: Leased::new(now, Duration::default(), vote),
            log_ids: log_id_list,
            membership_state: mem_state,
            snapshot_meta,

            // -- volatile fields: they are not persisted.
            last_seen_timestamp: applied_timestamp,
            last_leader_contact: None,
            last_inflight_id: 0,
            server_state: Default::default(),
            io_state: Valid::new(io_state),
            purge_upto: last_purged_log_id,
            progress_id_gen: SharedIdGenerator::new(),
        })
    }

    /// The saved vote must cover the latest log ID that startup will recover.
    fn validate_saved_vote(
        saved_vote: Option<&VoteOf<C>>,
        required_log_id: Option<&LogIdOf<C>>,
    ) -> Result<(), StorageError<C>> {
        let Some(log_id) = required_log_id else {
            return Ok(());
        };

        let covers_log =
            saved_vote.is_some_and(
                |vote| match vote.leader_id().to_committed().cmp(log_id.committed_leader_id()) {
                    Ordering::Less => false,
                    Ordering::Equal => vote.is_committed(),
                    Ordering::Greater => true,
                },
            );
        if covers_log {
            return Ok(());
        }

        let err = C::err_from_string(format!(
            "saved vote({}) does not cover recovery log ID({})",
            saved_vote.display(),
            log_id,
        ));
        Err(StorageError::read_vote(err))
    }

    /// Restore a transient state machine if the persistent snapshot is newer than `last_applied`.
    async fn restore_from_snapshot(
        &mut self,
        snapshot: Option<SmSnapshotOf<C, SM>>,
        last_applied: Option<&LogIdOf<C>>,
    ) -> Result<(), StorageError<C>> {
        let Some(snap) = snapshot else {
            return Ok(());
        };

        if snap.meta.last_log_id() > last_applied {
            tracing::info!(
                "Installing snapshot to restore transient state machine: snapshot_last_log_id: {}, last_applied: {}",
                snap.meta.last_log_id().display(),
                last_applied.display()
            );

            self.state_machine
                .install_snapshot(&snap.meta, snap.snapshot)
                .await
                .sto_write_snapshot(Some(snap.meta.signature()))?;

            tracing::info!(
                "Snapshot installed, state machine restored to snapshot position: new_last_applied: {}",
                snap.meta.last_log_id().display()
            );
        }

        Ok(())
    }

    /// Reconcile the log store `(last_purged_log_id, last_log_id]` with the state machine's
    /// `last_applied` position, removing logs that cannot form a consistent view with it.
    ///
    /// Mirrors snapshot installation at startup:
    /// - If `last_purged_log_id == last_applied`, the log starts right after `last_applied` and is
    ///   kept.
    /// - If `last_purged_log_id != last_applied` at an index `>= last_applied.index()`, the purged
    ///   history contradicts `last_applied`: fail fast with an inverted-log error.
    /// - If `last_log_id < last_applied` and is strictly shorter by index, purge through
    ///   `last_applied` to close the hole (e.g. a crash after snapshot install or state-machine
    ///   apply before the log flushed or purged).
    /// - If `last_applied.index()` falls inside `(last_purged_log_id, last_log_id]`:
    ///   - If the entry at `last_applied.index()` matches `last_applied`, the log is compatible:
    ///     keep it.
    ///   - If the entry is missing or differs from `last_applied`, truncate after
    ///     `last_purged_log_id` and purge through `last_applied`.
    async fn reconcile_log_with_applied(
        &mut self,
        last_applied: &Option<LogIdOf<C>>,
        last_purged_log_id: &mut Option<LogIdOf<C>>,
        last_log_id: &mut Option<LogIdOf<C>>,
    ) -> Result<(), StorageError<C>> {
        let Some(applied) = last_applied else {
            return Ok(());
        };

        if last_purged_log_id.next_index() >= last_applied.next_index() {
            // `applied.index()` is at or before `last_purged_log_id`.
            // `last_applied >= last_purged_log_id` was checked by the caller; a different purge
            // point at or past `applied.index()` contradicts committed purged history.
            return if last_purged_log_id.as_ref() == Some(applied) {
                Ok(())
            } else {
                let err = C::err_from_string(format!(
                    "inverted log order: last_applied({}) conflicts with last_purged_log_id({}); the store is corrupted",
                    applied,
                    last_purged_log_id.display(),
                ));
                Err(StorageError::read_logs(err))
            };
        }

        if last_log_id.next_index() < last_applied.next_index() {
            // `applied.index()` is past `last_log_id`.
            if *last_log_id < *last_applied {
                // Log is shorter than `last_applied`: purge through `last_applied` to close the
                // hole.
                tracing::info!(
                    "Clean the hole between last_log_id({}) and last_applied({}) by purging logs to {}",
                    last_log_id.display(),
                    applied,
                    applied,
                );
                self.log_store.purge(applied.clone()).await.sto_write_logs()?;
                *last_log_id = Some(applied.clone());
                *last_purged_log_id = Some(applied.clone());
            } else {
                // Shorter log ends with a higher-term uncommitted entry (`last_log_id >= applied`
                // at a smaller index). Truncate conflicting uncommitted entries and purge through
                // `applied` so the log store and RaftState remain consistent with `last_applied`.
                tracing::warn!(
                    "Recovering shorter incompatible log tail at startup: last_purged_log_id: {}, \
                     last_log_id: {}, last_applied: {}; truncating after {} and purging through {}",
                    last_purged_log_id.display(),
                    last_log_id.display(),
                    applied,
                    last_purged_log_id.display(),
                    applied,
                );
                self.log_store.truncate_after(last_purged_log_id.clone()).await.sto_write_logs()?;
                self.log_store.purge(applied.clone()).await.sto_write_logs()?;
                *last_purged_log_id = Some(applied.clone());
                *last_log_id = Some(applied.clone());
            }
            Ok(())
        } else {
            // `applied.index()` lies inside `(last_purged_log_id, last_log_id]`. Check whether
            // the log store agrees with `last_applied` at that index.
            let local_at_applied = {
                let mut log_reader = self.log_store.get_log_reader().await;
                log_reader.try_get_log_entry(applied.index()).await?.map(|e| e.log_id())
            };

            if local_at_applied.as_ref() == Some(applied) {
                Ok(())
            } else {
                // A newer leader can install a snapshot ending in an older term than the
                // uncommitted entries it replaces. Only an exact match establishes compatibility.
                tracing::warn!(
                    "Recovering incompatible log tail at startup: last_purged_log_id: {}, \
                     last_log_id: {}, entry_at_applied: {}, last_applied: {}; truncating after {} and purging through {}",
                    last_purged_log_id.display(),
                    last_log_id.display(),
                    local_at_applied.display(),
                    applied,
                    last_purged_log_id.display(),
                    applied,
                );

                // Truncate before purging so conflicting entries above `applied.index()`
                // (including stale uncommitted memberships) are removed before
                // `get_membership()` runs.
                self.log_store.truncate_after(last_purged_log_id.clone()).await.sto_write_logs()?;
                self.log_store.purge(applied.clone()).await.sto_write_logs()?;
                *last_purged_log_id = Some(applied.clone());
                *last_log_id = Some(applied.clone());
                Ok(())
            }
        }
    }

    /// Read log entries from [`RaftLogReader`] in chunks and apply them to the state machine.
    pub(crate) async fn reapply_committed(&mut self, mut start: u64, end: u64) -> Result<(), StorageError<C>> {
        let chunk_size = 64;

        tracing::info!(
            "re-apply log [{}..{}) in {} item chunks to state machine",
            start,
            end,
            chunk_size,
        );

        let mut log_reader = self.log_store.get_log_reader().await;

        while start < end {
            // `start + chunk_size` may exceed `u64::MAX` when `end` is near it.
            let full_chunk_end = start.saturating_add(chunk_size);
            let chunk_end = std::cmp::min(end, full_chunk_end);
            let entries = log_reader.try_get_log_entries(start..chunk_end).await.sto_read_logs()?;

            let first = entries.first().map(|ent| ent.index());
            let last = entries.last().map(|ent| ent.index());

            let make_err = || {
                let err = C::err_from_string(format!(
                    "Failed to get log entries, expected index: [{}, {}), got [{:?}, {:?})",
                    start, chunk_end, first, last
                ));

                tracing::error!("{}", err);
                err
            };

            if first != Some(start) {
                return Err(StorageError::read_log_at_index(start, make_err()));
            }
            if last != Some(chunk_end - 1) {
                return Err(StorageError::read_log_at_index(chunk_end - 1, make_err()));
            }

            tracing::info!(
                "re-apply {} log entries: [{}, {}),",
                chunk_end - start,
                start,
                chunk_end
            );
            let last_applied = entries.last().map(|e| e.log_id()).unwrap();
            let apply_items = entries.into_iter().map(|entry| Ok((entry, None)));
            let apply_stream = futures_util::stream::iter(apply_items);
            self.state_machine.apply(apply_stream).await.sto_apply(last_applied)?;

            start = chunk_end;
        }

        Ok(())
    }

    /// Returns the last two membership configs found in log or state machine.
    ///
    /// A raft node needs to store at most 2 membership config logs:
    /// - The first one must be committed, because raft allows proposing new membership only when
    ///   the previous one is committed.
    /// - The second may be committed or not.
    ///
    /// Because when handling append-entries RPC, (1) a raft follower will delete logs that are
    /// inconsistent with the leader,
    /// and (2) a membership will take effect at once it is written,
    /// a follower needs to revert the effective membership to a previous one.
    ///
    /// And because (3) there is at most one outstanding, uncommitted membership log,
    /// a follower only needs to revert at most one membership log.
    ///
    /// Thus, a raft node will only need to store at most two recent membership logs.
    pub async fn get_membership(&mut self) -> Result<MembershipStateOf<C>, StorageError<C>> {
        let applied = self.state_machine.applied_state().await.sto_read_sm()?;
        self.membership_from_applied(&applied).await
    }

    async fn membership_from_applied(
        &mut self,
        applied: &AppliedState<C>,
    ) -> Result<MembershipStateOf<C>, StorageError<C>> {
        let last_applied = applied.last_applied.as_ref().map(|entry| &entry.log_id);
        let sm_mem = applied.last_membership.as_ref();

        let (prev, last) = self.last_two_memberships_in_log(last_applied.next_index()).await?;
        tracing::debug!(
            "{}: membership_in_sm={:?}, membership_in_log={:?}, {:?}",
            func_name!(),
            sm_mem,
            prev,
            last
        );

        let res = match (prev, last) {
            // Of two membership entries in the log, the earlier one is committed.
            (Some(prev), Some(last)) => MembershipStateOf::<C>::new(Some(Arc::new(prev)), Some(Arc::new(last))),
            (None, Some(last)) => MembershipStateOf::<C>::new(sm_mem.cloned().map(Arc::new), Some(Arc::new(last))),
            (_, None) => {
                let membership = sm_mem.cloned().map(Arc::new);
                MembershipStateOf::<C>::new(membership.clone(), membership)
            }
        };

        Ok(res)
    }

    /// Get the last 2 membership configs found in the log, at or after `since_index`, the earlier
    /// first.
    ///
    /// It returns an empty `Vec` if the log holds none there, e.g., when logs are purged after
    /// being applied.
    #[since(
        version = "0.10.3",
        change = "deprecated, use `RaftLogReaderExt::last_membership_in_log()`"
    )]
    #[deprecated(since = "0.10.3", note = "use `RaftLogReaderExt::last_membership_in_log()` instead")]
    pub async fn last_membership_in_log(
        &mut self,
        since_index: u64,
    ) -> Result<Vec<StoredMembershipOf<C>>, StorageError<C>> {
        let (prev, last) = self.last_two_memberships_in_log(since_index).await?;
        Ok(prev
            .into_iter()
            .chain(last)
            .map(|entry| StoredMembershipOf::<C>::new(Some(entry.log_id), entry.payload))
            .collect())
    }

    /// Return the last two membership entries in the log at or after `since_index`, the earlier
    /// first.
    async fn last_two_memberships_in_log(
        &mut self,
        since_index: u64,
    ) -> Result<
        (
            Option<AtLogPositionOf<C, C::Membership>>,
            Option<AtLogPositionOf<C, C::Membership>>,
        ),
        StorageError<C>,
    > {
        let st = self.log_store.get_log_state().await.sto_read_logs()?;

        let start = std::cmp::max(st.last_purged_log_id.next_index(), since_index);
        let end = st.last_log_id.next_index();

        tracing::info!("load membership from log: [{}..{})", start, end);

        let mut log_reader = self.log_store.get_log_reader().await;
        let Some(last) = last_membership_position_in_log::<C, _>(&mut log_reader, start..end).await? else {
            return Ok((None, None));
        };

        let prev = last_membership_position_in_log::<C, _>(&mut log_reader, start..last.index()).await?;
        Ok((prev, Some(last)))
    }

    /// Get key-log-ids from the log store.
    ///
    /// Key-log-ids are the last log id of each Leader.
    async fn get_key_log_ids(
        &mut self,
        purged: Option<LogIdOf<C>>,
        last: Option<LogIdOf<C>>,
    ) -> Result<LogIdList<CommittedLeaderIdOf<C>>, StorageError<C>> {
        let mut log_reader = self.log_store.get_log_reader().await;

        let last = match last {
            None => return Ok(LogIdList::new(purged, vec![])),
            Some(x) => x,
        };

        if purged.index() == Some(last.index()) {
            // All logs are purged, no key_log_ids
            return Ok(LogIdList::new(Some(last), vec![]));
        }

        let first = log_reader.get_log_id(purged.next_index()).await?;

        let log_ids = log_reader.get_key_log_ids(first..=last).await.sto_read_logs()?;

        Ok(LogIdList::new(purged, log_ids))
    }
}

#[cfg(test)]
mod helper_test;
