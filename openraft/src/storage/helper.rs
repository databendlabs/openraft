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
use crate::entry::RaftEntry;
use crate::errors::StorageIOResult;
use crate::raft_state::IOState;
use crate::storage::RaftLogStorage;
use crate::storage::RaftStateMachine;
use crate::storage::log_reader_ext::RaftLogReaderExt;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::CommittedLeaderIdOf;
use crate::type_config::alias::LeaderIdOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::MembershipStateOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::type_config::alias::TermOf;
use crate::type_config::alias::VoteOf;
use crate::utime::Leased;
use crate::vote::RaftLeaderId;
use crate::vote::RaftVote;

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
    /// when the log store has no saved vote, so set it with [`Self::with_id`] before recovering
    /// the initial state.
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
    /// [`Self::get_initial_state`] needs the ID when the log store has no saved vote, such as on
    /// the first start of a node, because it then builds a default vote for this node. Without
    /// the ID, that call panics. When a vote is saved, the ID only labels diagnostic output.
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
    /// # Panics
    ///
    /// Panics if the log store has no saved vote and no node ID was set with [`Self::with_id`],
    /// because the default vote is built from this node's ID.
    pub async fn get_initial_state(&mut self) -> Result<RaftState<C>, StorageError<C>> {
        let mut log_reader = self.log_store.get_log_reader().await;
        let vote = log_reader.read_vote().await.sto_read_vote()?;
        // When absent, create a default value for this node.
        let vote = vote.unwrap_or_else(|| {
            let leader_id = LeaderIdOf::<C>::new(TermOf::<C>::default(), self.id.clone().unwrap());
            VoteOf::<C>::from_leader_id(leader_id, false)
        });

        let mut committed = self.log_store.read_committed().await.sto_read_logs()?;

        let st = self.log_store.get_log_state().await.sto_read_logs()?;
        let mut last_purged_log_id = st.last_purged_log_id;
        let mut last_log_id = st.last_log_id;

        let (last_applied, _) = self.state_machine.applied_state().await.sto_read_sm()?;

        tracing::info!(
            "get_initial_state: vote: {}, last_purged_log_id: {}, last_applied: {}, committed: {}, last_log_id: {}",
            vote,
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

        // For transient state machines: install persistent snapshot to restore state efficiently.
        self.restore_from_snapshot().await?;
        let (mut last_applied, _) = self.state_machine.applied_state().await.sto_read_sm()?;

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

        // Reconcile the log store `(last_purged_log_id, last_log_id]` with `last_applied` before
        // re-applying committed logs or discovering membership, similarly to installing a snapshot.
        //
        // Because log storage and state machine storage are separate, and `truncate_after` /
        // `purge` need not be durable, a crash can leave the log store shorter than `last_applied`,
        // missing entries before `last_applied`, or still holding an older uncommitted conflicting
        // tail. Remove incompatible logs to form a consistent view without relying on the optional
        // `committed` pointer.
        drop(log_reader);
        self.reconcile_log_with_applied(&vote, &last_applied, &mut last_purged_log_id, &mut last_log_id)
            .await?;

        // `committed < last_applied` is possible: `save_committed` is optional and may lag behind
        // an applied snapshot or be unimplemented.
        if committed < last_applied {
            committed = last_applied.clone();
        }

        // Re-apply log entries to recover SM to latest state.
        // For transient state machines, this re-applies logs from snapshot position to committed.
        if last_applied < committed {
            if committed.next_index() <= last_applied.next_index() {
                let err = C::err_from_string(format!(
                    "inverted log order: committed({}) is greater than last_applied({}) but not at a greater index; the store is corrupted",
                    committed.display(),
                    last_applied.display(),
                ));
                return Err(StorageError::read_logs(err));
            }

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

        let mem_state = self.get_membership().await?;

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
        let snapshot_last_log_id = snapshot.as_ref().and_then(|s| s.meta.last_log_id.clone());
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
            snapshot_meta.last_log_id.clone(),
            last_purged_log_id.clone(),
        );

        let now = C::now();

        Ok(RaftState {
            // The initial value for `vote` is the minimal possible value.
            // See: [Conditions for initialization][precondition]
            //
            // [precondition]: crate::docs::cluster_control::cluster_formation#preconditions-for-initialization
            //
            // Storage does not keep the lease of the vote: `Engine::startup()` renews it when the
            // vote is committed.
            vote: Leased::new(now, Duration::default(), vote),
            log_ids: log_id_list,
            membership_state: mem_state,
            snapshot_meta,

            // -- volatile fields: they are not persisted.
            last_leader_contact: None,
            last_inflight_id: 0,
            server_state: Default::default(),
            io_state: Valid::new(io_state),
            purge_upto: last_purged_log_id,
            progress_id_gen: SharedIdGenerator::new(),
        })
    }

    /// Restore state machine by installing snapshot if available and newer than last_applied.
    ///
    /// For transient state machines, this installs the last persistent snapshot to efficiently
    /// restore the state machine to a recent position.
    async fn restore_from_snapshot(&mut self) -> Result<(), StorageError<C>> {
        let (last_applied, _) = self.state_machine.applied_state().await.sto_read_sm()?;
        let snapshot = self.state_machine.get_current_snapshot().await.sto_read_snapshot(None)?;

        let Some(snap) = snapshot else {
            return Ok(());
        };

        if snap.meta.last_log_id > last_applied {
            tracing::info!(
                "Installing snapshot to restore transient state machine: snapshot_last_log_id: {}, last_applied: {}",
                snap.meta.last_log_id.display(),
                last_applied.display()
            );

            self.state_machine
                .install_snapshot(&snap.meta, snap.snapshot)
                .await
                .sto_write_snapshot(Some(snap.meta.signature()))?;

            tracing::info!(
                "Snapshot installed, state machine restored to snapshot position: new_last_applied: {}",
                snap.meta.last_log_id.display()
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
    ///     keep it (purging up to `last_applied` only if the oldest log at
    ///     `last_purged_log_id.next_index()` is missing, closing a prefix hole).
    ///   - Otherwise (a conflicting older-term entry or a missing entry at `last_applied.index()`),
    ///     verify that `vote` can own `last_applied` and the entry is not from a higher leader; if
    ///     so, truncate after `last_purged_log_id` and purge through `last_applied`. Otherwise fail
    ///     fast with an inverted-log error.
    async fn reconcile_log_with_applied(
        &mut self,
        vote: &VoteOf<C>,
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
            }
            // Otherwise `last_log_id >= last_applied` at a smaller index; nothing at
            // `applied.index()` in the log to inspect.
            Ok(())
        } else {
            // `applied.index()` lies inside `(last_purged_log_id, last_log_id]`. Check whether
            // the log store agrees with `last_applied` at that index.
            let (local_at_applied, oldest_missing) = {
                let mut log_reader = self.log_store.get_log_reader().await;
                let local = log_reader.try_get_log_entry(applied.index()).await?.map(|e| e.log_id());
                let oldest_idx = last_purged_log_id.next_index();
                let oldest_missing =
                    oldest_idx < applied.index() && log_reader.try_get_log_entry(oldest_idx).await?.is_none();
                (local, oldest_missing)
            };

            if local_at_applied.as_ref() == Some(applied) {
                if oldest_missing {
                    tracing::warn!(
                        "Found a hole before last_applied({}) at index {}; purging logs through {}",
                        applied,
                        last_purged_log_id.next_index(),
                        applied,
                    );
                    self.log_store.purge(applied.clone()).await.sto_write_logs()?;
                    *last_purged_log_id = Some(applied.clone());
                }
                Ok(())
            } else {
                // Conflict or hole at `applied.index()`. Recover only when `vote` can own
                // `applied` and any surviving entry at `applied.index()` is from an older leader
                // (`local < applied`).
                let vote_leader = vote.leader_id().to_committed();
                let vote_covers_applied = applied.committed_leader_id() < &vote_leader
                    || (vote.is_committed() && applied.committed_leader_id() == &vote_leader);
                let entry_is_older_or_missing = local_at_applied.as_ref().is_none_or(|local| local < applied);

                if vote_covers_applied && entry_is_older_or_missing {
                    tracing::warn!(
                        "Recovering incompatible log tail at startup: vote: {}, last_purged_log_id: {}, \
                         last_log_id: {}, entry_at_applied: {}, last_applied: {}; truncating after {} and purging through {}",
                        vote,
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
                } else {
                    let err = C::err_from_string(format!(
                        "inverted log order: last_applied({}) in the state machine conflicts with log store \
                         (vote: {}, last_purged: {}, entry_at_applied: {}, last_log_id: {}); the store is corrupted",
                        applied,
                        vote,
                        last_purged_log_id.display(),
                        local_at_applied.display(),
                        last_log_id.display(),
                    ));
                    Err(StorageError::read_logs(err))
                }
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
        let (last_applied, sm_mem) = self.state_machine.applied_state().await.sto_read_sm()?;

        let log_mem = self.last_membership_in_log(last_applied.next_index()).await?;
        tracing::debug!(
            "{}: membership_in_sm={:?}, membership_in_log={:?}",
            func_name!(),
            sm_mem,
            log_mem
        );

        // There 2 membership configs in logs.
        if log_mem.len() == 2 {
            return Ok(MembershipStateOf::<C>::new(
                Arc::new(log_mem[0].clone()),
                Arc::new(log_mem[1].clone()),
            ));
        }

        let effective = if log_mem.is_empty() {
            sm_mem.clone()
        } else {
            log_mem[0].clone()
        };

        let res = MembershipStateOf::<C>::new(Arc::new(sm_mem), Arc::new(effective));

        Ok(res)
    }

    /// Get the last 2 membership configs found in the log.
    ///
    /// This method returns at most membership logs with the greatest log index which is
    /// `>=since_index`. If no such membership log is found, it returns `None`, e.g., when logs
    /// are cleaned after being applied.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn last_membership_in_log(
        &mut self,
        since_index: u64,
    ) -> Result<Vec<StoredMembershipOf<C>>, StorageError<C>> {
        let st = self.log_store.get_log_state().await.sto_read_logs()?;

        let mut end = st.last_log_id.next_index();

        tracing::info!("load membership from log: [{}..{})", since_index, end);

        let start = std::cmp::max(st.last_purged_log_id.next_index(), since_index);
        let step = 64;

        let mut res = vec![];
        let mut log_reader = self.log_store.get_log_reader().await;

        while start < end {
            let step_start = std::cmp::max(start, end.saturating_sub(step));
            let entries = log_reader.try_get_log_entries(step_start..end).await.sto_read_logs()?;

            for ent in entries.iter().rev() {
                if let Some(mem) = ent.get_membership() {
                    let em = StoredMembershipOf::<C>::new(Some(ent.log_id()), mem);
                    res.insert(0, em);
                    if res.len() == 2 {
                        return Ok(res);
                    }
                }
            }

            end = end.saturating_sub(step);
        }

        Ok(res)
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
