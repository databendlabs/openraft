use std::fmt;
use std::sync::Arc;

use display_more::DisplayOptionExt;
use openraft_macros::since;

use crate::Instant;
use crate::RaftTypeConfig;
use crate::core::ServerState;
use crate::display_ext::DisplayBTreeMapOptValue;
use crate::errors::Fatal;
use crate::metrics::HeartbeatMetrics;
use crate::metrics::ReplicationMetrics;
use crate::metrics::SerdeInstant;
use crate::type_config::alias::InstantOf;
#[cfg(feature = "metrics-logids")]
use crate::type_config::alias::LogIdListOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::SerdeInstantOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::type_config::alias::VoteOf;
use crate::vote::raft_vote::RaftVoteExt;

/// Comprehensive metrics describing the current state of a Raft node.
///
/// `RaftMetrics` provides real-time observability into a Raft node's operation, including its
/// role, log state, cluster membership, and replication progress.
///
/// # Structure
///
/// Metrics are organized into logical groups:
///
/// - **Node State**: `id`, `state`, `current_leader`, `running_state`
/// - **Log State**: `last_log_index`, `last_applied`, `snapshot`, `purged`
/// - **Voting State**: `current_term`, `vote`
/// - **Leader Metrics** (only when leader): `heartbeat`, `replication`, `last_quorum_acked`
/// - **Follower Metrics**: `last_leader_contact`
/// - **Cluster Config**: `membership_config`
///
/// # Usage
///
/// Access metrics through the watch channel returned by [`Raft::metrics`]:
///
/// ```no_run
/// # use std::time::Duration;
/// # use openraft::metrics::WaitError;
/// # use openraft::storage::RaftStateMachine;
/// # use openraft::{Raft, RaftTypeConfig};
/// use openraft::ServerState;
/// use openraft::async_runtime::WatchReceiver;
///
/// # async fn example<C, SM>(raft: &Raft<C, SM>, timeout: Duration) -> Result<(), WaitError>
/// # where
/// #     C: RaftTypeConfig,
/// #     SM: RaftStateMachine<C>,
/// # {
/// let metrics_rx = raft.metrics();
///
/// // Read current metrics. The guard returned by `borrow_watched()` can hold a read lock, as
/// // Tokio's does, that blocks Raft from publishing new metrics. End the guard before any
/// // `.await`, such as the waits below, which need those updates.
/// {
///     let metrics = metrics_rx.borrow_watched();
///     println!("Node state: {:?}", metrics.state);
///     println!("Current leader: {:?}", metrics.current_leader);
/// }
///
/// // Wait for specific conditions
/// raft.wait(None).state(ServerState::Leader, "become leader").await?;
/// raft.wait(Some(timeout)).applied_index(Some(10), "log-10 applied").await?;
/// # Ok(())
/// # }
/// ```
///
/// # Leader-Specific Metrics
///
/// When this node is the leader, `heartbeat` and `replication` fields contain detailed information
/// about follower/learner connectivity and replication progress:
///
/// - `heartbeat`: Last acknowledged time for each node (for detecting offline nodes)
/// - `replication`: Replication state including `matched` log index for each node
///
/// These fields are `None` when the node is a follower or candidate.
///
/// # See Also
///
/// - [`Raft::metrics`](crate::Raft::metrics) for obtaining the metrics channel
/// - [`Wait`](crate::metrics::Wait) for waiting on specific metric conditions
/// - [`RaftDataMetrics`] for additional data-plane metrics
/// - [`RaftServerMetrics`] for server operational metrics
///
/// [`Raft::metrics`]: crate::Raft::metrics
#[since]
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub struct RaftMetrics<C: RaftTypeConfig> {
    /// The running state of the Raft node, or a fatal error if the node has stopped.
    pub running_state: Result<(), Fatal<C>>,

    /// The ID of the Raft node.
    pub id: C::NodeId,

    // ---
    // --- data ---
    // ---
    /// The current term of the Raft node.
    pub current_term: C::Term,

    /// The last flushed vote observed by RaftCore. Its term can lag [`Self::current_term`] until
    /// RaftCore handles a completion report covering the new vote.
    pub vote: VoteOf<C>,

    /// The last log index has been appended to this Raft node's log.
    pub last_log_index: Option<u64>,

    /// The last log ID known to this node as committed, i.e., safe to apply to the local state
    /// machine.
    ///
    /// This is the **local committed** value, which may lag behind the
    /// [**cluster-committed**](Self::cluster_committed) value (the actual quorum-acknowledged
    /// frontier) due to network delays or out-of-order RPC delivery. See [`commit`] for the full
    /// explanation of the distinction.
    ///
    /// [`commit`]: crate::docs::protocol::commit
    #[since(version = "0.10.0")]
    pub local_committed: Option<LogIdOf<C>>,

    /// The last log ID known to be committed by a quorum of the cluster, as last reported by the
    /// leader.
    ///
    /// This is the **cluster-committed** value. It may lead
    /// [`local_committed`](Self::local_committed) on a node that has not yet received the
    /// corresponding log entries. See [`commit`] for the full explanation of the distinction.
    ///
    /// With [`Config::enable_relaxed_read`](crate::Config::enable_relaxed_read), a leader
    /// reports the smaller of its committed and applied log IDs, so on a follower this value lags
    /// the quorum-granted commit. A follower can see it move back when a new leader takes over.
    ///
    /// [`commit`]: crate::docs::protocol::commit
    #[since(version = "0.10.0")]
    pub cluster_committed: Option<LogIdOf<C>>,

    /// The last log ID known to this node as committed.
    #[deprecated(
        since = "0.10.0",
        note = "use `local_committed` instead, or `cluster_committed` for the quorum-granted commit"
    )]
    pub committed: Option<LogIdOf<C>>,

    /// The last log index has been applied to this Raft node's state machine.
    pub last_applied: Option<LogIdOf<C>>,

    /// The ID of the last log entry included in this node's latest snapshot, which is the
    /// `last_log_id` in that snapshot's [`SnapshotMeta`](crate::storage::SnapshotMeta).
    ///
    /// At startup, the latest snapshot is the one that [`get_current_snapshot()`] returns. A
    /// snapshot that this node builds, or installs from the leader, counts once the build or the
    /// installation finishes.
    ///
    /// It is `None` when there is no snapshot, or when the snapshot includes no log entry.
    ///
    /// [`get_current_snapshot()`]: crate::storage::RaftStateMachine::get_current_snapshot
    pub snapshot: Option<LogIdOf<C>>,

    /// The last log id that has purged from storage, inclusive.
    ///
    /// `purged` is also the first log id Openraft knows, although the corresponding log entry has
    /// already been deleted.
    pub purged: Option<LogIdOf<C>>,

    /// The list of log IDs, one per leader, tracking the last log entry from each leader.
    ///
    /// Only available when the `metrics-logids` feature is enabled.
    #[since(version = "0.10.0")]
    #[cfg(feature = "metrics-logids")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub log_id_list: LogIdListOf<C>,

    // ---
    // --- cluster ---
    // ---
    /// The state of the Raft node.
    pub state: ServerState,

    /// The current cluster leader.
    pub current_leader: Option<C::NodeId>,

    /// For a leader, it is the elapsed time in milliseconds since the most recently acknowledged
    /// timestamp by a quorum.
    ///
    /// It is `None` if this node is not leader, or the leader is not yet acknowledged by a quorum.
    /// Being acknowledged means receiving a reply of
    /// `AppendEntries`(`AppendEntriesRequest.vote.committed == true`).
    /// Receiving a reply of `RequestVote`(`RequestVote.vote.committed == false`) does not count
    /// because a node will not maintain a lease for a vote with `committed == false`.
    ///
    /// This duration is used by the application to assess the likelihood that the leader has lost
    /// synchronization with the cluster.
    /// A longer duration without acknowledgment may suggest a higher probability of the leader
    /// being partitioned from the cluster.
    ///
    /// Use `last_quorum_acked` instead, which is an absolute timestamp.
    /// This value relates to the time when metrics are reported, which may behind the current time
    /// by an unknown duration. `RaftCore` reports metrics only when it wakes up, so on an idle
    /// leader with heartbeats off, which nothing wakes, this value stops growing.
    #[since(version = "0.10.1", change = "stops growing on an idle leader with heartbeats off")]
    #[deprecated(since = "0.10.0", note = "use `last_quorum_acked` instead.")]
    pub millis_since_quorum_ack: Option<u64>,

    /// For a leader, it is the most recently acknowledged timestamp by a quorum.
    ///
    /// It is `None` if this node is not leader, or the leader is not yet acknowledged by a quorum.
    /// Being acknowledged means receiving a reply of
    /// `AppendEntries`(`AppendEntriesRequest.vote.committed == true`).
    /// Receiving a reply of `RequestVote`(`RequestVote.vote.committed == false`) does not count
    /// because a node will not maintain a lease for a vote with `committed == false`.
    ///
    /// This timestamp can be used by the application to assess the likelihood that the leader has
    /// lost synchronization with the cluster.
    /// An older value may suggest a higher probability of the leader being partitioned from the
    /// cluster.
    #[since(version = "0.10.0")]
    pub last_quorum_acked: Option<SerdeInstantOf<C>>,

    /// When this node last accepted an `AppendEntries` or full snapshot vote from the remote
    /// leader identified by its current committed vote. An append with a log conflict still counts.
    ///
    /// This timestamp is not persisted. It is `None` after restart or a vote change until this
    /// node accepts replication from the new leader, and is always `None` on the leader itself.
    /// Contact does not imply a valid quorum lease or that the local log is caught up.
    #[since(version = "0.10.1")]
    pub last_leader_contact: Option<SerdeInstantOf<C>>,

    /// The current membership config of the cluster.
    pub membership_config: Arc<StoredMembershipOf<C>>,

    /// The last membership config that this node knows to be committed.
    ///
    /// It lags behind [`membership_config`](Self::membership_config) until the log entry holding
    /// that config is committed. When the two are equal, that entry is committed, or this node
    /// knows no membership entry yet and both are the default, with no log ID.
    ///
    /// Equality does not mean that a membership change has finished, because the committed entry
    /// can hold an intermediate joint config. When [`Raft::change_membership()`] needs a joint
    /// config, it first commits an entry holding the joint config, and the two fields are equal
    /// until this node appends the entry holding the target config. If the change fails between
    /// these steps, the cluster can stay in the joint config.
    ///
    /// `change_membership()` returns `Ok` only after the entry holding the target config is
    /// committed and applied, so a successful response shows that the change has finished. To
    /// observe this in a node's metrics, wait until the log ID of this field reaches the `log_id`
    /// of that response, which identifies the target entry.
    ///
    /// [`Raft::change_membership()`]: crate::Raft::change_membership
    #[since(version = "0.10.0")]
    pub committed_membership_config: Arc<StoredMembershipOf<C>>,

    /// Heartbeat metrics. It is Some() only when this node is leader.
    ///
    /// This field records a mapping between a node's ID and the time of the
    /// last acknowledged heartbeat or replication to this node.
    ///
    /// This duration since the recorded time can be used by applications to
    /// guess if a follower/learner node is offline, longer duration suggests
    /// a higher possibility of that.
    #[since(version = "0.10.0")]
    pub heartbeat: Option<HeartbeatMetrics<C>>,

    // ---
    // --- replication ---
    // ---
    /// The replication states. It is Some() only when this node is leader.
    pub replication: Option<ReplicationMetrics<C>>,
}

impl<C> fmt::Display for RaftMetrics<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Metrics{{")?;

        write!(
            f,
            "id:{}, {:?}, term:{}, vote:{}, last_log:{}, local_committed:{}, cluster_committed:{}, last_applied:{}, leader:{}",
            self.id,
            self.state,
            self.current_term,
            self.vote,
            self.last_log_index.display(),
            self.local_committed.display(),
            self.cluster_committed.display(),
            self.last_applied.display(),
            self.current_leader.display(),
        )?;

        if let Some(quorum_acked) = &self.last_quorum_acked {
            write!(
                f,
                "(quorum_acked_time:{}, {:?} ago)",
                quorum_acked,
                quorum_acked.elapsed()
            )?;
        } else {
            write!(f, "(quorum_acked_time:None)")?;
        }

        write!(f, ", ")?;
        write!(
            f,
            "membership:{}, committed_membership:{}, snapshot:{}, purged:{}, replication:{{{}}}, heartbeat:{{{}}}",
            self.membership_config,
            self.committed_membership_config,
            self.snapshot.display(),
            self.purged.display(),
            self.replication.as_ref().map(DisplayBTreeMapOptValue).display(),
            self.heartbeat.as_ref().map(DisplayBTreeMapOptValue).display(),
        )?;

        write!(f, "}}")?;
        Ok(())
    }
}

impl<C> RaftMetrics<C>
where C: RaftTypeConfig
{
    /// Create initial metrics for a new Raft node with the given ID.
    pub fn new_initial(id: C::NodeId) -> Self {
        let vote = VoteOf::<C>::new_with_default_term(id.clone());
        #[allow(deprecated)]
        Self {
            running_state: Ok(()),
            id,

            current_term: Default::default(),
            vote,
            last_log_index: None,
            local_committed: None,
            committed: None,
            cluster_committed: None,
            last_applied: None,
            snapshot: None,
            purged: None,

            #[cfg(feature = "metrics-logids")]
            log_id_list: Default::default(),

            state: Default::default(),
            current_leader: None,
            millis_since_quorum_ack: None,
            last_quorum_acked: None,
            last_leader_contact: None,
            membership_config: Arc::new(StoredMembershipOf::<C>::default()),
            committed_membership_config: Arc::new(StoredMembershipOf::<C>::default()),
            replication: None,
            heartbeat: None,
        }
    }
}

/// Subset of RaftMetrics, only include data-related metrics
#[since(
    version = "0.10.3",
    change = "added `last_leader_contact`, moved from `RaftServerMetrics`"
)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub struct RaftDataMetrics<C: RaftTypeConfig> {
    /// The last log id.
    pub last_log: Option<LogIdOf<C>>,
    /// The last log ID known to this node as committed, i.e., safe to apply to the local state
    /// machine.
    ///
    /// This is the **local committed** value, which may lag behind the
    /// [**cluster-committed**](Self::cluster_committed) value (the actual quorum-acknowledged
    /// frontier) due to network delays or out-of-order RPC delivery. See [`commit`] for the full
    /// explanation of the distinction.
    ///
    /// [`commit`]: crate::docs::protocol::commit
    #[since(version = "0.10.0")]
    pub local_committed: Option<LogIdOf<C>>,
    /// The last log ID known to be committed by a quorum of the cluster, as last reported by the
    /// leader.
    ///
    /// This is the **cluster-committed** value. It may lead
    /// [`local_committed`](Self::local_committed) on a node that has not yet received the
    /// corresponding log entries. See [`commit`] for the full explanation of the distinction.
    ///
    /// With [`Config::enable_relaxed_read`](crate::Config::enable_relaxed_read), a leader
    /// reports the smaller of its committed and applied log IDs, so on a follower this value lags
    /// the quorum-granted commit. A follower can see it move back when a new leader takes over.
    ///
    /// [`commit`]: crate::docs::protocol::commit
    #[since(version = "0.10.0")]
    pub cluster_committed: Option<LogIdOf<C>>,
    /// The last log ID known to this node as committed.
    #[deprecated(
        since = "0.10.0",
        note = "use `local_committed` instead, or `cluster_committed` for the quorum-granted commit"
    )]
    pub committed: Option<LogIdOf<C>>,
    /// The last applied log id.
    pub last_applied: Option<LogIdOf<C>>,
    /// The last log id in the last snapshot.
    pub snapshot: Option<LogIdOf<C>>,
    /// The last purged log id.
    pub purged: Option<LogIdOf<C>>,

    /// The list of log IDs, one per leader, tracking the last log entry from each leader.
    ///
    /// Only available when the `metrics-logids` feature is enabled.
    #[since(version = "0.10.0")]
    #[cfg(feature = "metrics-logids")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub log_id_list: LogIdListOf<C>,

    /// For a leader, it is the elapsed time in milliseconds since the most recently acknowledged
    /// timestamp by a quorum.
    ///
    /// It is `None` if this node is not leader, or the leader is not yet acknowledged by a quorum.
    /// Being acknowledged means receiving a reply of
    /// `AppendEntries`(`AppendEntriesRequest.vote.committed == true`).
    /// Receiving a reply of `RequestVote`(`RequestVote.vote.committed == false`) does not count
    /// because a node will not maintain a lease for a vote with `committed == false`.
    ///
    /// This duration is used by the application to assess the likelihood that the leader has lost
    /// synchronization with the cluster.
    /// A longer duration without acknowledgment may suggest a higher probability of the leader
    /// being partitioned from the cluster.
    ///
    /// `RaftCore` reports metrics only when it wakes up, so on an idle leader with heartbeats off,
    /// which nothing wakes, this value stops growing. `last_quorum_acked` stays exact.
    #[since(version = "0.10.1", change = "stops growing on an idle leader with heartbeats off")]
    #[deprecated(since = "0.10.0", note = "use `last_quorum_acked` instead.")]
    pub millis_since_quorum_ack: Option<u64>,

    /// For a leader, it is the most recently acknowledged timestamp by a quorum.
    ///
    /// It is `None` if this node is not leader, or the leader is not yet acknowledged by a quorum.
    /// Being acknowledged means receiving a reply of
    /// `AppendEntries`(`AppendEntriesRequest.vote.committed == true`).
    /// Receiving a reply of `RequestVote`(`RequestVote.vote.committed == false`) does not count
    /// because a node will not maintain a lease for a vote with `committed == false`.
    ///
    /// This timestamp can be used by the application to assess the likelihood that the leader has
    /// lost synchronization with the cluster.
    /// An older value may suggest a higher probability of the leader being partitioned from the
    /// cluster.
    #[since(version = "0.10.0")]
    pub last_quorum_acked: Option<SerdeInstant<InstantOf<C>>>,

    /// The timestamp of the last contact with the remote leader.
    /// See [`RaftMetrics::last_leader_contact`].
    ///
    /// A follower refreshes it on every accepted `AppendEntries`, as it moves
    /// [`last_log`](Self::last_log).
    #[since(version = "0.10.3", change = "moved from `RaftServerMetrics`")]
    pub last_leader_contact: Option<SerdeInstantOf<C>>,

    /// Replication metrics for each node, available only on the leader.
    pub replication: Option<ReplicationMetrics<C>>,

    /// Heartbeat metrics. It is Some() only when this node is leader.
    ///
    /// This field records a mapping between a node's ID and the time of the
    /// last acknowledged heartbeat or replication to this node.
    ///
    /// This duration since the recorded time can be used by applications to
    /// guess if a follower/learner node is offline, longer duration suggests
    /// a higher possibility of that.
    #[since(version = "0.10.0")]
    pub heartbeat: Option<HeartbeatMetrics<C>>,
}

impl<C> fmt::Display for RaftDataMetrics<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DataMetrics{{")?;

        write!(
            f,
            "last_log:{}, local_committed:{}, cluster_committed:{}, last_applied:{}, snapshot:{}, purged:{}",
            self.last_log.display(),
            self.local_committed.display(),
            self.cluster_committed.display(),
            self.last_applied.display(),
            self.snapshot.display(),
            self.purged.display(),
        )?;

        if let Some(quorum_acked) = &self.last_quorum_acked {
            write!(
                f,
                ", quorum_acked_time:({}, {:?} ago)",
                quorum_acked,
                quorum_acked.elapsed()
            )?;
        } else {
            write!(f, ", quorum_acked_time:None")?;
        }

        write!(
            f,
            ", replication:{{{}}}, heartbeat:{{{}}}",
            self.replication.as_ref().map(DisplayBTreeMapOptValue).display(),
            self.heartbeat.as_ref().map(DisplayBTreeMapOptValue).display(),
        )?;

        write!(f, "}}")?;
        Ok(())
    }
}

/// Subset of RaftMetrics, only include server-related metrics
///
/// It changes only on server state transitions, such as a new vote, server state or membership
/// config, so that a subscriber is not woken on every append. A field that changes with every
/// append belongs to [`RaftDataMetrics`].
#[since(
    version = "0.10.3",
    change = "removed `last_leader_contact`, moved to `RaftDataMetrics`"
)]
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub struct RaftServerMetrics<C: RaftTypeConfig> {
    /// The ID of this Raft node.
    pub id: C::NodeId,

    /// The last flushed vote, the same as [`RaftMetrics::vote`]: the newest vote that
    /// [`RaftLogStorage::save_vote()`] has persisted.
    ///
    /// When this node changes its vote, this field keeps the previous vote until RaftCore handles
    /// a completion report covering the new one. [`state`](Self::state),
    /// [`current_leader`](Self::current_leader), and [`RaftMetrics::current_term`] can reflect
    /// the new vote sooner.
    ///
    /// While log storage holds no vote, this field is the initial vote: the default term and this
    /// node's ID, not committed.
    ///
    /// [`RaftLogStorage::save_vote()`]: crate::storage::RaftLogStorage::save_vote
    pub vote: VoteOf<C>,

    /// The current server state (Leader, Follower, Candidate, etc.), or `Shutdown` once the node
    /// has stopped.
    pub state: ServerState,
    /// The ID of the current leader, if known.
    pub current_leader: Option<C::NodeId>,

    /// The current membership configuration.
    pub membership_config: Arc<StoredMembershipOf<C>>,

    /// The last membership config that this node knows to be committed.
    ///
    /// It lags behind [`membership_config`](Self::membership_config) until the log entry holding
    /// that config is committed. When the two are equal, that entry is committed, or this node
    /// knows no membership entry yet. Equality does not mean that a membership change has
    /// finished: see [`RaftMetrics::committed_membership_config`].
    #[since(version = "0.10.0")]
    pub committed_membership_config: Arc<StoredMembershipOf<C>>,
}

impl<C> fmt::Display for RaftServerMetrics<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ServerMetrics{{")?;

        write!(
            f,
            "id:{}, {:?}, vote:{}, leader:{}, membership:{}, committed_membership:{}",
            self.id,
            self.state,
            self.vote,
            self.current_leader.display(),
            self.membership_config,
            self.committed_membership_config,
        )?;

        write!(f, "}}")?;
        Ok(())
    }
}

impl<C> RaftServerMetrics<C>
where C: RaftTypeConfig
{
    /// Create initial server metrics for a new Raft node.
    ///
    /// The vote is initialized with the default term (0) and the given node id,
    /// representing the initial state before any leader election has occurred.
    pub(crate) fn new_initial(id: C::NodeId) -> Self {
        let vote = VoteOf::<C>::new_with_default_term(id.clone());
        Self {
            id,
            vote,
            state: Default::default(),
            current_leader: None,
            membership_config: Arc::new(Default::default()),
            committed_membership_config: Arc::new(Default::default()),
        }
    }
}

#[cfg(test)]
#[cfg(feature = "metrics-logids")]
mod tests {
    use crate::engine::log_id_list::LogIdList;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::metrics::RaftDataMetrics;
    use crate::metrics::RaftMetrics;
    use crate::type_config::alias::LogIdListOf;

    #[test]
    fn test_raft_metrics_new_initial_has_empty_log_id_list() {
        let m = RaftMetrics::<UTConfig>::new_initial(0);
        assert_eq!(m.log_id_list, LogIdListOf::<UTConfig>::default());
    }

    #[test]
    fn test_raft_data_metrics_default_has_empty_log_id_list() {
        let m = RaftDataMetrics::<UTConfig>::default();
        assert_eq!(m.log_id_list, LogIdListOf::<UTConfig>::default());
    }

    #[test]
    fn test_raft_metrics_log_id_list_equality() {
        let list = LogIdList::new(None, vec![log_id(1, 0, 3), log_id(2, 0, 5)]);

        let mut m1 = RaftMetrics::<UTConfig>::new_initial(0);
        m1.log_id_list = list.clone();

        let mut m2 = RaftMetrics::<UTConfig>::new_initial(0);
        m2.log_id_list = list;

        assert_eq!(m1, m2);
    }

    #[test]
    fn test_raft_metrics_log_id_list_inequality() {
        let mut m1 = RaftMetrics::<UTConfig>::new_initial(0);
        m1.log_id_list = LogIdList::new(None, vec![log_id(1, 0, 3)]);

        let mut m2 = RaftMetrics::<UTConfig>::new_initial(0);
        m2.log_id_list = LogIdList::new(None, vec![log_id(2, 0, 5)]);

        assert_ne!(m1, m2);
    }

    #[test]
    #[allow(deprecated)]
    fn test_raft_data_metrics_log_id_list_equality() {
        let list = LogIdList::new(None, vec![log_id(1, 0, 3), log_id(2, 0, 5)]);

        let m1 = RaftDataMetrics::<UTConfig> {
            log_id_list: list.clone(),
            ..Default::default()
        };

        let m2 = RaftDataMetrics::<UTConfig> {
            log_id_list: list,
            ..Default::default()
        };

        assert_eq!(m1, m2);
    }
}
