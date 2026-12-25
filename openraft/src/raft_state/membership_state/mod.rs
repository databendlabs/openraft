use std::borrow::Cow;
use std::error::Error;
use std::fmt;
use std::sync::Arc;

use display_more::DisplayOptionExt;
use openraft_macros::since;
use validit::Validate;

use crate::LogIdOptionExt;
use crate::errors::ChangeMembershipError;
use crate::errors::ErrorSource;
use crate::errors::InProgress;
use crate::errors::MembershipError;
use crate::errors::UnsupportedMembershipTransition;

#[cfg(test)]
mod change_membership_test;
#[cfg(test)]
mod membership_state_test;

use crate::impls::NoTimestamp;
use crate::log_id::LogId;
use crate::membership::RaftMembership;
use crate::membership::RaftMembershipEdit;
use crate::membership::RaftMembershipExt;
use crate::storage::AtLogPosition;
use crate::timestamp::RaftTimestamp;
use crate::vote::RaftCommittedLeaderId;

/// The state of membership configs a raft node needs to know.
///
/// `MembershipState` is a minimal store of the membership log and the membership state machine:
/// - `committed` is the membership state machine, i.e., the last committed membership;
/// - `effective` is the last membership log, and thus plays the role of a log entry: the last seen
///   membership, committed or not.
///
/// A raft node needs to store at most 2 membership config logs:
/// - The first(committed) one must have been committed, because (1): raft allows proposing new
///   membership only when the previous one is committed.
/// - The second(effective) may be committed or not.
///
/// From (1) we have:
/// (2) there is at most one outstanding, uncommitted membership log. On
/// either leader or follower, the second last one must have been committed.
/// A committed log must be consistent with the leader.
///
/// (3) By raft design, the last membership takes effect.
///
/// When handling append-entries RPC:
/// (4) a raft follower will delete logs that are inconsistent with the leader.
///
/// From (3) and (4), a follower needs to revert the effective membership to the previous one.
///
/// From (2), a follower only needs to revert at most one membership log.
///
/// Thus, a raft node will only need to store at most two recent membership logs.
/// A missing entry is `None`; a present entry retains its log ID and timestamp.
#[since(
    version = "0.10.3",
    change = "added timestamp type `T` and store memberships as optional `AtLogPosition` values"
)]
#[since(
    version = "0.10.0",
    change = "from `MembershipState<C>` to `MembershipState<CLID, Mem>`"
)]
#[derive(Debug, Clone)]
#[derive(PartialEq, Eq)]
pub struct MembershipState<CLID, Mem, T = NoTimestamp>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    committed: Option<Arc<AtLogPosition<CLID, Mem, T>>>,
    effective: Option<Arc<AtLogPosition<CLID, Mem, T>>>,
}

impl<CLID, Mem, T> Default for MembershipState<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl<CLID, Mem, T> fmt::Display for MembershipState<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "MembershipState{{committed: {}, effective: {}}}",
            self.committed().display(),
            self.effective().display()
        )
    }
}

impl<CLID, Mem, T> MembershipState<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    pub(crate) fn new(
        committed: Option<Arc<AtLogPosition<CLID, Mem, T>>>,
        effective: Option<Arc<AtLogPosition<CLID, Mem, T>>>,
    ) -> Self {
        Self { committed, effective }
    }

    /// Returns whether `id` is a voter or learner in the effective membership.
    pub(crate) fn contains(&self, id: &Mem::NodeId) -> bool {
        self.effective_membership().contains(id)
    }

    /// Returns whether `id` may campaign under the effective membership.
    ///
    /// This uses the latest membership even before its log entry commits.
    /// Election triggers use [`Self::is_campaigner_in_effective_or_committed`] instead.
    pub(crate) fn is_campaigner(&self, id: &Mem::NodeId) -> bool {
        self.effective_membership().is_campaigner(id)
    }

    /// Whether a node may campaign according to its effective or committed membership.
    ///
    /// A removed campaigner may need to regain leadership to finish the membership change.
    /// It remains eligible until the membership change commits, even if retained as a learner.
    /// Voting and quorum checks use only the effective membership.
    pub(crate) fn is_campaigner_in_effective_or_committed(&self, id: &Mem::NodeId) -> bool {
        self.is_campaigner(id) || self.committed_membership().is_campaigner(id)
    }

    /// Builds a new membership configuration by applying changes to the current configuration.
    ///
    /// It returns the target of `change` when `supports_direct_transition_to()` holds from the
    /// effective membership to the target. Otherwise it returns the `joint_with()` of the two,
    /// which needs no check: every read quorum of the joint is a read quorum of both memberships,
    /// and the same holds for write quorums. Both memberships passed
    /// `ensure_read_write_quorums_intersect()`, so on each step to and from the joint, every read
    /// quorum of one side intersects every write quorum of the other side.
    ///
    /// E.g.(`cicj` is a joint membership of `ci` and `cj`, and for any two of `c1`, `c2`, `c3`, a
    /// quorum of one can miss a quorum of the other):
    /// - from `c1` to `c1`, it returns `c1`
    /// - from `c1` to `c2`, it returns `c1c2`
    /// - from `c1c2` to `c2`, it returns `c2`
    /// - from `c1c2` to `c1`, it returns `c1`
    /// - from `c1c2` to `c3`, it returns `c1c2c3`
    ///
    /// * `changes`: The changes to apply to the current membership configuration.
    /// * `retain` specifies whether to retain the removed voters as learners, i.e., nodes that
    ///   continue to receive log replication from the leader.
    ///
    /// Returns the next membership and, for a joint step, the exact target to append afterward.
    ///
    /// This function ensures that the cluster will have at least one voter in the new membership
    /// configuration.
    pub(crate) fn next_membership<Edit, E>(
        &self,
        change: Edit,
        retain: bool,
    ) -> Result<(Mem, Option<Mem>), ChangeMembershipError<CLID, Mem::NodeId, E>>
    where
        Edit: RaftMembershipEdit<Mem>,
        E: ErrorSource,
    {
        self.ensure_committed()?;

        let effective = self.effective_membership();
        let wrap = |error| E::from_error(&error);
        let goal = change.apply(&effective, retain);
        let goal = goal.map_err(|error| error.map_user_defined(wrap))?;
        goal.ensure_non_empty_config()?;
        goal.ensure_voters_have_nodes().map_err(MembershipError::<_, E>::from)?;
        goal.ensure_write_voters_receive_logs()?;
        goal.ensure_read_write_quorums_intersect()?;
        if effective.allows_direct_transition_to(&goal) {
            return Ok((goal, None));
        }

        let joint = effective.joint_with(&goal);
        Ok((joint, Some(goal)))
    }

    /// Validates a membership a caller wants appended as one log entry, without an intermediate
    /// joint membership.
    ///
    /// It rejects the request unless every one of these holds:
    ///
    /// - The last membership log is committed, so the effective membership is also the last
    ///   committed one, the parent this transition starts from.
    /// - `proposed` is a valid membership on its own, and it defines a quorum. A public constructor
    ///   is not enough of a guarantee: deserialization, [`Membership::new()`],
    ///   [`Membership::default()`] and [`Membership::new_with_defaults()`] can all produce a value
    ///   with no voter set at all, or with an empty one.
    /// - Every write voter of `proposed` has [`NodeRole::ReceiveLogs`], so it can acknowledge logs.
    /// - `read_write_quorums_intersect()` returns `Some(true)` for `proposed`, so every read quorum
    ///   of it intersects every write quorum.
    /// - `proposed` keeps the [`Node`] of every node id the effective membership already knows.
    /// - The transition from the effective membership to `proposed` is one that a direct append
    ///   supports.
    ///
    /// [`Membership::new()`]: crate::Membership::new
    /// [`Membership::default()`]: crate::Membership::default
    /// [`Membership::new_with_defaults()`]: crate::Membership::new_with_defaults
    /// [`Node`]: crate::Node
    /// [`NodeRole::ReceiveLogs`]: crate::membership::NodeRole::ReceiveLogs
    pub(crate) fn validate_append_membership<E>(
        &self,
        proposed: &Mem,
    ) -> Result<(), ChangeMembershipError<CLID, Mem::NodeId, E>>
    where
        E: ErrorSource,
    {
        self.ensure_committed()?;
        proposed.ensure_non_empty_config()?;
        proposed.ensure_voters_have_nodes().map_err(MembershipError::<_, E>::from)?;
        proposed.ensure_write_voters_receive_logs()?;
        proposed.ensure_read_write_quorums_intersect()?;

        let effective = self.effective_membership();

        effective.ensure_node_metadata_unchanged(proposed)?;

        let compatible = effective.allows_direct_transition_to(proposed);
        if !compatible {
            let err = UnsupportedMembershipTransition {
                previous: effective.to_string(),
                proposed: proposed.to_string(),
            };
            return Err(err.into());
        }

        Ok(())
    }

    /// Ensures that the latest membership has been committed.
    ///
    /// Returns Ok if the last membership is committed, or an InProgress error
    /// otherwise, to indicate a change-membership request should be rejected.
    fn ensure_committed(&self) -> Result<(), InProgress<CLID>> {
        let effective = self.effective_log_id();
        let committed = self.committed_log_id();

        if effective == committed {
            return Ok(());
        }

        Err(InProgress {
            committed: committed.cloned(),
            membership_log_id: effective.cloned(),
        })
    }

    /// Commit the effective membership config if `committed_log_id` is greater than or equal to
    /// its log id.
    ///
    /// Committing replaces `self.committed`(the membership state machine) with
    /// `self.effective`(the last membership log).
    pub(crate) fn commit(&mut self, committed_log_id: &Option<LogId<CLID>>) {
        let current = self.committed_log_id();
        let last = self.effective_log_id();

        // `current == last` means the effective membership is already committed.
        if committed_log_id.as_ref() >= last && current < last {
            debug_assert!(committed_log_id.index() >= last.index());
            self.committed = self.effective.clone();
        }
    }

    /// Install the membership config carried by a snapshot.
    ///
    /// Both arguments must describe the same valid snapshot. Its last applied membership is
    /// committed, and that membership's log index, if present, is at or before
    /// `snapshot_last_log_index`.
    ///
    /// If the local effective membership has no log ID or its index is at or before
    /// `snapshot_last_log_index`, replace both the committed and effective memberships with the
    /// snapshot's membership, even if its entry is older than the local effective entry.
    /// Otherwise, keep the local effective membership and update the committed membership only
    /// if the snapshot's membership has a greater log ID than the local committed membership.
    pub(crate) fn install_membership_snapshot(
        &mut self,
        membership_snapshot: Option<&AtLogPosition<CLID, Mem, T>>,
        snapshot_last_log_index: u64,
    ) {
        // Snapshot install purges every log entry up to snapshot_last_log_index.
        let effective_is_purged = self.effective_log_id().index() <= Some(snapshot_last_log_index);

        if effective_is_purged {
            self.committed = membership_snapshot.cloned().map(Arc::new);
            self.effective = self.committed.clone();
            return;
        }

        let snapshot_log_id = membership_snapshot.map(|entry| &entry.log_id);
        let committed_log_id = self.committed_log_id();
        if snapshot_log_id == committed_log_id {
            debug_assert_eq!(
                membership_snapshot.map(|entry| &entry.payload),
                self.committed().map(|entry| &entry.payload),
                "the same log id implies the same membership"
            );
        }

        // Compare log IDs, not timestamps, to decide which membership is newer.
        if snapshot_log_id > committed_log_id {
            self.committed = membership_snapshot.cloned().map(Arc::new);
        }
    }

    /// Append a membership config `m`.
    ///
    /// It assumes `self.effective` does not conflict with the leader's log, i.e.:
    /// - Leader appends a new membership,
    /// - Or a follower has confirmed preceding logs matches the leaders' and appends membership
    ///   received from the leader.
    pub(crate) fn append(&mut self, entry: AtLogPosition<CLID, Mem, T>) {
        let effective = self.effective_log_id();
        debug_assert!(
            Some(&entry.log_id) > effective,
            "new membership must have a greater log id"
        );
        debug_assert!(
            Some(entry.index()) > effective.index(),
            "new membership must have a greater index"
        );

        // Openraft allows at most one uncommitted membership config.
        self.committed = self.effective.replace(Arc::new(entry));
    }

    /// Truncate membership state if the log is truncated since `since`(inclusive).
    ///
    /// Returns whether the effective membership changed.
    ///
    /// It will reset `self.effective` to `self.committed`. Only the effective could be truncated
    /// when a new leader tries to truncate follower logs that the leader does not have.
    ///
    /// If the effective membership is from a conflicting log,
    /// the membership state has to revert to the last committed membership config.
    /// See: [Effective-membership](crate::docs::data::effective_membership)
    ///
    /// ```text
    /// committed_membership, ... since, ... effective_membership // log
    /// ^                                    ^
    /// |                                    |
    /// |                                    last membership      // before deleting since..
    /// last membership                                           // after  deleting since..
    /// ```
    pub(crate) fn truncate(&mut self, since: u64) -> bool {
        debug_assert!(
            since >= self.committed_log_id().next_index(),
            "committed log should never be truncated: committed membership cannot conflict with the leader"
        );

        if Some(since) <= self.effective_log_id().index() {
            tracing::debug!(
                "effective membership is in conflicting logs, revert it to last committed: effective: {}, committed: {}",
                self.effective().display(),
                self.committed().display()
            );

            self.effective = self.committed.clone();
            return true;
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn set_effective(&mut self, entry: AtLogPosition<CLID, Mem, T>) {
        self.effective = Some(Arc::new(entry));
    }

    /// Returns the last committed membership's position, if any.
    #[since(version = "0.10.3", change = "returns an optional membership position")]
    pub fn committed(&self) -> Option<&AtLogPosition<CLID, Mem, T>> {
        self.committed.as_deref()
    }

    /// Returns the last seen membership's position, committed or not, if any.
    #[since(version = "0.10.3", change = "returns an optional membership position")]
    pub fn effective(&self) -> Option<&AtLogPosition<CLID, Mem, T>> {
        self.effective.as_deref()
    }

    pub(crate) fn shared_committed(&self) -> Option<Arc<AtLogPosition<CLID, Mem, T>>> {
        self.committed.clone()
    }

    pub(crate) fn shared_effective(&self) -> Option<Arc<AtLogPosition<CLID, Mem, T>>> {
        self.effective.clone()
    }

    /// Returns the log ID of the last committed membership, if any.
    #[since(version = "0.10.3")]
    pub fn committed_log_id(&self) -> Option<&LogId<CLID>> {
        self.committed().map(|entry| &entry.log_id)
    }

    /// Returns the log ID of the last seen membership, if any.
    #[since(version = "0.10.3")]
    pub fn effective_log_id(&self) -> Option<&LogId<CLID>> {
        self.effective().map(|entry| &entry.log_id)
    }

    pub(crate) fn committed_membership(&self) -> Cow<'_, Mem> {
        self.committed().map_or_else(|| Cow::Owned(Mem::default()), |entry| Cow::Borrowed(&entry.payload))
    }

    pub(crate) fn effective_membership(&self) -> Cow<'_, Mem> {
        self.effective().map_or_else(|| Cow::Owned(Mem::default()), |entry| Cow::Borrowed(&entry.payload))
    }
}

impl<CLID, Mem, T> Validate for MembershipState<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn validate(&self) -> Result<(), Box<dyn Error>> {
        validit::less_equal!(self.committed_log_id(), self.effective_log_id());
        validit::less_equal!(self.committed_log_id().index(), self.effective_log_id().index());
        Ok(())
    }
}
