//! Implement blocking-mode write operations for Raft.
//! Blocking-mode write API blocks until the write operation is completed.
//! It waits on a responder that it creates internally and does not use
//! [`RaftTypeConfig::Responder`].

use openraft_macros::since;

use crate::Raft;
use crate::RaftTypeConfig;
use crate::batch::Batch;
use crate::errors::ClientWriteError;
use crate::errors::RaftError;
use crate::errors::into_raft_result::IntoRaftResult;
#[cfg(doc)]
use crate::impls::ChangeMembers;
use crate::membership::RaftMembershipEditOps;
use crate::raft::ChangeMembershipOutcome;
use crate::raft::ChangeMembershipRequest;
use crate::raft::ClientWriteResponse;
#[cfg(doc)]
use crate::raft::ManagementApi;
use crate::raft::Precondition;
use crate::storage::RaftStateMachine;
use crate::type_config::alias::BatchOf;
use crate::type_config::alias::MembershipEditOf;

/// Implement blocking mode write operations those reply on oneshot channel for communication
/// between Raft core and client.
impl<C, SM> Raft<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    /// Propose a cluster configuration change.
    ///
    /// The target, the membership that applying `members` produces, has to hold a node for each of
    /// its voters and for each node ID that `members` sets a role for, otherwise it fails with
    /// [`LearnerNotFound`]. Add new voters as learners first with [`Self::add_learner()`], then
    /// wait for each to replicate through the latest membership entry. A blocking `add_learner`
    /// waits only through its own admission entry. By default, the leader rejects a new voter
    /// that is not in the committed membership, has no recent RPC acknowledgement, or has not
    /// replicated enough logs. See [`VoterPromotionError`] and
    /// [`Config::allow_unvalidated_voters`]. The same check applies to
    /// [`Self::change_membership_if()`] and [`Self::change_membership_with_payload()`].
    ///
    /// Internally:
    /// - If openraft can prove that every quorum of the current config intersects every quorum of
    ///   the proposed one, such as when the change adds or removes one voter, it proposes the
    ///   uniform config directly.
    /// - Otherwise, it proposes a **joint** config first. When the **joint** config is committed,
    ///   it proposes the uniform config.
    ///
    /// Read more about the behavior of [joint
    /// consensus](crate::docs::cluster_control::joint_consensus).
    ///
    /// If `retain` is `true`, then all the members not existing in the new membership
    /// will be turned into learners, otherwise will be removed.
    /// If `retain` is `false`, the removed voter will be removed from the cluster.
    /// Existing learners will not be affected.
    ///
    /// Example of `retain` usage:
    /// If the original membership is `{"voter":{1,2,3}, "nodes":{1,2,3,4,5}}`, where `nodes`
    /// includes node information of both voters and learners. In this case, `4,5` are learners.
    /// Call `change_membership` with `voters={2,3,4}`, then:
    ///    - If `retain` is `true`, the committed new membership is
    ///     `{"voters":{2,3,4}, "nodes":{1,2,3,4,5}}`, node `1` is turned into a learner.
    ///    - Otherwise if `retain` is `false`, then the new membership is `{"voters":{2,3,4},
    ///      "nodes":{2,3,4,5}}`, in which the removed voters `1` are removed from the cluster. `5`
    ///      is not affected.
    ///
    /// If it loses leadership or crashed before committing the second **uniform** config log, the
    /// cluster is left in the **joint** config.
    ///
    /// Until this leader commits a log entry of its own term, it fails with
    /// [`UncommittedLeaderLog`] and writes no log.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use std::collections::BTreeSet;
    ///
    /// // Change membership to nodes {2, 3, 4}, keeping removed voters as learners
    /// let new_voters = BTreeSet::from([2, 3, 4]);
    /// raft.change_membership(new_voters, true).await?;
    ///
    /// // Change membership to nodes {3, 4, 5}, removing node 2 from cluster
    /// let new_voters = BTreeSet::from([3, 4, 5]);
    /// raft.change_membership(new_voters, false).await?;
    /// ```
    ///
    /// [`UncommittedLeaderLog`]: crate::errors::UncommittedLeaderLog
    /// [`LearnerNotFound`]: crate::errors::LearnerNotFound
    /// [`VoterPromotionError`]: crate::errors::VoterPromotionError
    /// [`Config::allow_unvalidated_voters`]: crate::Config::allow_unvalidated_voters
    #[since(version = "0.10.3", change = "check new voters before appending the membership")]
    #[since(version = "0.10.0", change = "the second step appends the target of the edit")]
    #[since(
        version = "0.10.0",
        change = "the joint entry keeps every config of the starting membership"
    )]
    #[since(
        version = "0.10.0",
        change = "take `impl Into<MembershipEditOf<C>>` instead of `impl Into<ChangeMembers>`"
    )]
    #[since(
        version = "0.10.0",
        change = "skip the joint entry when every old quorum intersects every new quorum"
    )]
    #[tracing::instrument(level = "info", skip_all)]
    pub async fn change_membership(
        &self,
        members: impl Into<MembershipEditOf<C>>,
        retain: bool,
    ) -> Result<ClientWriteResponse<C>, RaftError<C, ClientWriteError<C>>> {
        self.management_api()
            .change_membership(members, retain, BatchOf::<C, _>::of([]))
            .await
            .into_raft_result()
    }

    /// Propose a cluster configuration change from a [`ChangeMembershipRequest`].
    ///
    /// A request without an application-defined payload starts each physical log entry from a
    /// separate `C::Payload::blank()`. [`ChangeMembershipRequest::with_payload()`] supplies
    /// separate application-defined bases instead. OpenRaft calls `with_membership()` on each
    /// base payload with the membership computed for that physical log entry.
    ///
    /// Request preconditions follow the same two-step rules as [`Self::change_membership_if()`].
    /// They guard the first proposal. OpenRaft updates the membership-log precondition for a
    /// possible uniform proposal and carries over only the committed-leader precondition.
    ///
    /// A voter change may append an intermediate joint entry followed by the target.
    /// `with_payload()` binds the joint payload to the intermediate entry, and the uniform payload
    /// to the entry that holds the target, whatever its shape: a custom edit may return a joint
    /// target. A change needs no intermediate entry when openraft can prove that every quorum of
    /// the current config intersects every quorum of the target, such as when it moves no voter,
    /// or adds or removes one voter. Such a change drops the joint payload and writes its single
    /// entry with the uniform payload. If `with_membership()` preserves application data, the state
    /// machine applies each payload at its corresponding log ID.
    ///
    /// Both supplied payloads are serialized, stored, and replicated when the change requires two
    /// physical entries.
    ///
    /// If the uniform proposal fails, the joint entry is already committed, but another membership
    /// entry may have replaced it as the effective membership. [`Self::change_membership_if()`]
    /// lists how the uniform proposal's guards fail. A retry first reads the current membership,
    /// then derives the new request's edit and preconditions from it, such as
    /// [`Precondition::LastMembershipLogId`] with that membership's log id, and supplies the
    /// payloads again.
    ///
    /// The returned [`ChangeMembershipOutcome`] always contains the response of the target entry
    /// in `uniform`, and of the intermediate entry in `joint` when the change wrote one.
    #[since(version = "0.10.0", change = "the second step appends the target of the edit")]
    #[since(
        version = "0.10.0",
        change = "the joint entry keeps every config of the starting membership"
    )]
    #[since(
        version = "0.10.0",
        change = "skip the joint entry when every old quorum intersects every new quorum"
    )]
    #[since(
        version = "0.10.0",
        change = "accept a request with an optional payload and preconditions"
    )]
    #[since(version = "0.10.0", change = "added payload-aware membership change API")]
    #[tracing::instrument(level = "info", skip_all)]
    pub async fn change_membership_with_payload(
        &self,
        request: ChangeMembershipRequest<C>,
    ) -> Result<ChangeMembershipOutcome<C>, RaftError<C, ClientWriteError<C>>> {
        self.management_api().change_membership_with_payload(request).await.into_raft_result()
    }

    /// Propose a cluster configuration change only if every [`Precondition`] is satisfied.
    ///
    /// This is [`Self::change_membership()`] with a compare-and-set guard: the Raft core checks
    /// every precondition against its state before proposing the change, and fails with
    /// [`ClientWriteError::PreconditionFailed`] if any of them does not hold.
    ///
    /// Passing [`Precondition::LastMembershipLogId`] serializes concurrent membership changes:
    /// the change is proposed only while the effective membership is still the one the caller
    /// based its decision on.
    ///
    /// # Preconditions and the two-step change
    ///
    /// A voter change that needs a joint config is proposed in two steps, a **joint** config and
    /// then a **uniform** config that flattens it, and the preconditions given here guard the
    /// first. Appending the joint entry moves the last log id and the effective membership log id
    /// past what the caller observed, so only [`Precondition::CommittedLeaderId`] carries over to
    /// the flattening step. Openraft adds a [`Precondition::LastMembershipLogId`] with the joint
    /// entry's log id to that step, checked after the carried leader guard.
    ///
    /// An error from the flattening step does not mean nothing was written: the first step returns
    /// only after the joint entry is committed. The joint config need not be the effective
    /// membership any longer, though. The flattening step's guards fail in two ways:
    ///
    /// - [`LastMembershipLogIdMismatch`]: another membership entry, such as one from a concurrent
    ///   membership change, was appended after the joint entry and replaced it as the effective
    ///   membership. `expected` holds the joint entry's log id, a value the caller never passed,
    ///   and `actual` holds the log id of the replacing entry.
    /// - [`CommittedLeaderIdMismatch`]: the caller passed [`Precondition::CommittedLeaderId`], and
    ///   between the two steps the leader changed and this node became leader again in a later
    ///   term. `expected` holds the leader id the caller passed. Because the leader guard is
    ///   checked first, this error says nothing about the membership: it may still be the joint
    ///   config, or another membership entry may have replaced it.
    ///
    /// When this node is no longer the leader, the flattening step fails with
    /// [`ClientWriteError::ForwardToLeader`] instead.
    ///
    /// Before retrying after any of these errors, read `last` from [`RaftMetrics::membership`]
    /// and derive the new edit and preconditions from it,
    /// including a [`Precondition::LastMembershipLogId`] with its log id.
    ///
    /// [`LastMembershipLogIdMismatch`]: crate::errors::PreconditionFailed::LastMembershipLogIdMismatch
    /// [`CommittedLeaderIdMismatch`]: crate::errors::PreconditionFailed::CommittedLeaderIdMismatch
    /// [`RaftMetrics::membership`]: crate::metrics::RaftMetrics::membership
    #[since(version = "0.10.0", change = "the second step appends the target of the edit")]
    #[since(
        version = "0.10.0",
        change = "the joint entry keeps every config of the starting membership"
    )]
    #[since(
        version = "0.10.0",
        change = "take `impl Into<MembershipEditOf<C>>` instead of `impl Into<ChangeMembers>`"
    )]
    #[since(
        version = "0.10.0",
        change = "skip the joint entry when every old quorum intersects every new quorum"
    )]
    #[since(version = "0.10.0")]
    #[tracing::instrument(level = "info", skip_all)]
    pub async fn change_membership_if(
        &self,
        members: impl Into<MembershipEditOf<C>>,
        retain: bool,
        preconditions: impl IntoIterator<Item = Precondition<C>>,
    ) -> Result<ClientWriteResponse<C>, RaftError<C, ClientWriteError<C>>> {
        self.management_api()
            .change_membership(members, retain, BatchOf::<C, _>::of(preconditions))
            .await
            .into_raft_result()
    }

    /// Append a caller-built membership as one log entry, with no intermediate joint membership.
    ///
    /// This is Raft's single-step (single-server) membership change, generalized: besides the
    /// one-voter step it also accepts a caller-built joint membership. It is not the default way
    /// to change membership. The caller supplies the whole stored membership here — every voter
    /// set, every learner and every node's metadata — and openraft checks only the transition
    /// rule and the rejections below. Prefer [`Self::change_membership()`], which derives all of
    /// that from the current membership, unless you know exactly what this method will write.
    ///
    /// Unlike [`Self::change_membership()`], which may compute a joint config and then flatten it
    /// in a second entry, this method writes exactly the `membership` given, in one physical log
    /// entry. It never adds a joint membership and never flattens one, so a caller-built joint
    /// membership of any number of voter sets is stored as it is. It returns after that entry is
    /// committed and applied.
    ///
    /// `payload` is the base entry payload. This method calls
    /// [`RaftPayload::with_membership()`] on it, and that implementation decides how much of the
    /// base survives: if it preserves application data, the data and the membership are stored
    /// and applied at one log id. The default `EntryPayload::with_membership()` returns
    /// `EntryPayload::Membership`, so it replaces an `EntryPayload::Normal(data)` base and the
    /// state machine never receives `data`. A caller with no application data passes
    /// `C::Payload::blank()`.
    ///
    /// # Accepted transitions
    ///
    /// [`RaftMembership::supports_direct_transition_to()`] of the last committed membership must
    /// return `true` for the proposed one, so the membership type decides which transitions are
    /// accepted. The default [`Membership`] accepts a transition whose quorum intersection it can
    /// prove cheaply: a voter set of one membership and a voter set of the other have intersecting
    /// majorities, i.e. every majority of the first intersects every majority of the second.
    ///
    /// Anything else fails with [`UnsupportedMembershipTransition`]. When either membership has
    /// more than one voter set, the error is a limit of this rule, not proof that the transition
    /// is unsafe.
    ///
    /// # Rejections that write no log
    ///
    /// - [`InProgress`], while the preceding membership is not committed yet.
    /// - [`UncommittedLeaderLog`], until this leader commits a log entry of its own term. This
    ///   holds even after the preceding membership commits and the leader holds a valid lease.
    /// - [`EmptyMembership`], when the read or the write quorum set of the proposed membership has
    ///   no usable quorum.
    /// - [`LearnerNotFound`], when a quorum ID of the proposed membership has no node.
    /// - [`WriteVoterWithoutReceiveLogs`], when a write voter of the proposed membership does not
    ///   have [`NodeRole::ReceiveLogs`].
    /// - [`UnprovenReadWriteIntersection`], when openraft cannot prove that every read quorum of
    ///   the proposed membership intersects every write quorum.
    /// - [`NodeMetadataChanged`], when the proposed membership gives a different `Node` to a node
    ///   id the cluster already knows. An intentional metadata update is still
    ///   [`ChangeMembers::SetNodes`].
    /// - [`VoterPromotionError`], when a new voter is not yet admitted, reachable, or caught up.
    ///   See [`Config::allow_unvalidated_voters`].
    /// - [`ClientWriteError::PreconditionFailed`], when any supplied [`Precondition`] does not
    ///   hold. All preconditions are checked before anything is validated or written.
    ///
    /// A caller that derives the proposed membership from an observed one must pass
    /// [`Precondition::LastMembershipLogId`] with that membership's log id. Without it, a
    /// membership change proposed in between is silently overwritten.
    ///
    /// # Examples
    ///
    /// Promote learner `4` to a voter of `{1,2,3}`. Node `4` must already be a learner, so
    /// that `observed` carries its `Node`: `Membership::new()` returns `NodeNotFound` for a
    /// voter whose metadata is absent.
    ///
    /// ```ignore
    /// let observed = raft.metrics().borrow_watched().membership.last.clone().expect("initialized cluster");
    ///
    /// let voters = BTreeSet::from([1, 2, 3, 4]);
    /// let nodes = observed.payload.nodes().map(|(id, n)| (id.clone(), n.clone()));
    /// let proposed = Membership::new(vec![voters], nodes.collect::<BTreeMap<_, _>>())?;
    ///
    /// raft.append_membership(proposed, MyPayload::blank(), [Precondition::LastMembershipLogId {
    ///     last_membership_log_id: Some(observed.log_id()),
    /// }])
    /// .await?;
    /// ```
    ///
    /// Move from the uniform `{1,2,3}` to a joint membership of three voter sets, where nodes `4`
    /// through `7` are already learners. It is accepted because `{1,2,3}` appears in both:
    ///
    /// ```ignore
    /// let observed = raft.metrics().borrow_watched().membership.last.clone().expect("initialized cluster");
    ///
    /// let configs = vec![
    ///     BTreeSet::from([1, 2, 3]),
    ///     BTreeSet::from([3, 4, 5]),
    ///     BTreeSet::from([5, 6, 7]),
    /// ];
    /// let nodes = observed.payload.nodes().map(|(id, n)| (id.clone(), n.clone()));
    /// let proposed = Membership::new(configs, nodes.collect::<BTreeMap<_, _>>())?;
    ///
    /// raft.append_membership(proposed, MyPayload::blank(), [Precondition::LastMembershipLogId {
    ///     last_membership_log_id: Some(observed.log_id()),
    /// }])
    /// .await?;
    /// ```
    ///
    /// [`RaftPayload::with_membership()`]: crate::entry::RaftPayload::with_membership
    /// [`RaftMembership::supports_direct_transition_to()`]: crate::membership::RaftMembership::supports_direct_transition_to
    /// [`Membership`]: crate::Membership
    /// [`UnsupportedMembershipTransition`]: crate::errors::UnsupportedMembershipTransition
    /// [`InProgress`]: crate::errors::InProgress
    /// [`UncommittedLeaderLog`]: crate::errors::UncommittedLeaderLog
    /// [`EmptyMembership`]: crate::errors::EmptyMembership
    /// [`LearnerNotFound`]: crate::errors::LearnerNotFound
    /// [`WriteVoterWithoutReceiveLogs`]: crate::errors::WriteVoterWithoutReceiveLogs
    /// [`NodeRole::ReceiveLogs`]: crate::membership::NodeRole::ReceiveLogs
    /// [`UnprovenReadWriteIntersection`]: crate::errors::UnprovenReadWriteIntersection
    /// [`NodeMetadataChanged`]: crate::errors::NodeMetadataChanged
    /// [`VoterPromotionError`]: crate::errors::VoterPromotionError
    /// [`Config::allow_unvalidated_voters`]: crate::Config::allow_unvalidated_voters
    #[since(version = "0.10.3", change = "check new voters before appending the membership")]
    #[since(
        version = "0.10.0",
        change = "accept a transition when an old voter set and a new voter set have intersecting majorities"
    )]
    #[since(version = "0.10.0")]
    #[tracing::instrument(level = "info", skip_all)]
    pub async fn append_membership(
        &self,
        membership: C::Membership,
        payload: C::Payload,
        preconditions: impl IntoIterator<Item = Precondition<C>>,
    ) -> Result<ClientWriteResponse<C>, RaftError<C, ClientWriteError<C>>> {
        self.management_api()
            .append_membership(membership, payload, BatchOf::<C, _>::of(preconditions))
            .await
            .into_raft_result()
    }

    /// Add a new learner raft node, optionally, blocking until up-to-speed.
    ///
    /// Available when `C::MembershipEdit` implements [`RaftMembershipEditOps`] for `C::Membership`.
    /// All provided edit types support this optional capability. General membership changes
    /// do not require it.
    ///
    /// - Add a node as learner into the cluster.
    /// - Setup replication from leader to it.
    ///
    /// If `blocking` is `true`, this function blocks until the leader believes the logs on the new
    /// node are up to date, i.e., ready to join the cluster, as a voter, by calling
    /// `change_membership`. Catch-up requires replication through the learner's membership entry
    /// and a lag no greater than [`Config::replication_lag_threshold`]. The wait is best-effort: if
    /// leadership is lost, the learner is removed, or Raft shuts down after committing the
    /// membership entry, this method still returns the membership write response. Use
    /// [`Wait::replication`] when the application needs to distinguish these outcomes or impose
    /// a timeout.
    ///
    /// The wait also ends, and this method returns the response, once the effective membership
    /// gives the node no [`NodeRole::ReceiveLogs`]. The leader sends no log to a node without this
    /// role, for example a re-added voter that only votes, so replication to it may never catch up.
    /// [`Wait::replication`] keeps waiting for such a node until its timeout.
    ///
    /// If blocking is `false`, this function returns at once as successfully setting up the
    /// replication.
    ///
    /// If the node to add is already a voter or learner, it will still re-add it.
    ///
    /// Until this leader commits a log entry of its own term, it fails with
    /// [`UncommittedLeaderLog`] and writes no log.
    ///
    /// A `node` is able to store the network address of a node. Thus, an application does not
    /// need another store for mapping node-id to ip-addr when implementing the RaftNetwork.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use openraft::BasicNode;
    ///
    /// // Add node 4 as a learner (non-blocking)
    /// let node = BasicNode { addr: "127.0.0.1:8083".to_string() };
    /// raft.add_learner(4, node, false).await?;
    ///
    /// // Add node 5 as a learner and wait for it to catch up (blocking)
    /// let node = BasicNode { addr: "127.0.0.1:8084".to_string() };
    /// raft.add_learner(5, node, true).await?;
    /// ```
    ///
    /// [`UncommittedLeaderLog`]: crate::errors::UncommittedLeaderLog
    /// [`Config::replication_lag_threshold`]: crate::Config::replication_lag_threshold
    /// [`Wait::replication`]: crate::metrics::Wait::replication
    /// [`NodeRole::ReceiveLogs`]: crate::membership::NodeRole::ReceiveLogs
    ///
    /// Generic wrappers must carry the optional capability bound:
    ///
    /// ```no_run
    /// use openraft::{Raft, RaftTypeConfig};
    /// use openraft::membership::RaftMembershipEditOps;
    /// use openraft::storage::RaftStateMachine;
    ///
    /// async fn add<C, SM>(raft: &Raft<C, SM>, id: C::NodeId, node: C::Node)
    /// where
    ///     C: RaftTypeConfig,
    ///     C::MembershipEdit: RaftMembershipEditOps<C::Membership>,
    ///     SM: RaftStateMachine<C>,
    /// {
    ///     raft.add_learner(id, node, true).await.unwrap();
    /// }
    /// ```
    ///
    /// Without that bound, learner addition is unavailable:
    ///
    /// ```compile_fail
    /// use openraft::{Raft, RaftTypeConfig};
    /// use openraft::storage::RaftStateMachine;
    ///
    /// async fn add<C, SM>(raft: &Raft<C, SM>, id: C::NodeId, node: C::Node)
    /// where
    ///     C: RaftTypeConfig,
    ///     SM: RaftStateMachine<C>,
    /// {
    ///     raft.add_learner(id, node, true).await.unwrap();
    /// }
    /// ```
    #[since(
        version = "0.10.2",
        change = "with `blocking`, stops waiting for a node without `ReceiveLogs`"
    )]
    #[since(
        version = "0.10.0",
        change = "requires the optional RaftMembershipEditOps capability"
    )]
    #[tracing::instrument(level = "debug", skip(self, id), fields(target=display(&id)))]
    pub async fn add_learner(
        &self,
        id: C::NodeId,
        node: C::Node,
        blocking: bool,
    ) -> Result<ClientWriteResponse<C>, RaftError<C, ClientWriteError<C>>>
    where
        MembershipEditOf<C>: RaftMembershipEditOps<C::Membership>,
    {
        self.management_api().add_learner(id, node, blocking).await.into_raft_result()
    }
}
