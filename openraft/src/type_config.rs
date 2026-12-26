//! Define the configuration of types used by the Raft, such as [`NodeId`], log [`Payload`], etc.
//!
//! [`NodeId`]: `RaftTypeConfig::NodeId`
//! [`Payload`]: `RaftTypeConfig::Payload`

pub mod async_runtime;
pub(crate) mod util;

use std::fmt::Debug;

pub use async_runtime::AsyncRuntime;
pub use async_runtime::OneshotSender;
use openraft_macros::since;
pub use util::TypeConfigExt;

use crate::AppData;
use crate::AppDataResponse;
use crate::Node;
use crate::NodeId;
use crate::OptionalSend;
use crate::OptionalSync;
use crate::batch::Batch;
use crate::entry::RaftPayload;
use crate::errors::ErrorSource;
use crate::membership::RaftMembership;
use crate::membership::RaftMembershipEdit;
use crate::raft::responder::Responder;
use crate::timestamp::RaftTimestamp;
use crate::vote::RaftLeaderId;
use crate::vote::RaftTerm;
use crate::vote::raft_vote::RaftVote;

/// Type configuration for customizing Raft components.
///
/// `RaftTypeConfig` defines all pluggable types used by Raft, including application data types,
/// node identifiers, async runtime, and internal data structures. Applications implement this
/// trait (typically via the [`declare_raft_types!`] macro) to configure Raft for their needs.
///
/// # Examples
///
/// ## Minimal Configuration
///
/// Use defaults for all types except application data:
///
/// ```ignore
/// openraft::declare_raft_types!(
///     pub MyTypeConfig:
///         D = String,
///         R = String,
/// );
/// ```
///
/// ## Full Configuration
///
/// Specify all types explicitly:
///
/// ```ignore
/// openraft::declare_raft_types!(
///     pub MyTypeConfig:
///         D                = ClientRequest,
///         R                = ClientResponse,
///         NodeId           = u64,
///         Node             = openraft::impls::BasicNode,
///         Term             = u64,
///         LeaderId         = openraft::impls::leader_id_adv::LeaderId<Self::Term, Self::NodeId>,
///         Vote             = openraft::impls::Vote<Self::LeaderId>,
///         Membership       = openraft::impls::Membership<Self::NodeId, Self::Node>,
///         MembershipEdit   = openraft::impls::ChangeMembers<Self::NodeId, Self::Node>,
///         Timestamp        = openraft::impls::NoTimestamp,
///         Payload          = openraft::impls::EntryPayload<Self::D, Self::Membership>,
///         Responder<T>     = openraft::impls::OneshotResponder<Self, T>,
///         Batch<T>         = openraft::impls::InlineBatch<T>,
///         AsyncRuntime     = openraft::impls::TokioRuntime,
///         ErrorSource      = openraft::impls::BoxedErrorSource,
/// );
/// ```
///
/// Then use your config with Raft:
///
/// ```ignore
/// type MyRaft = Raft<MyTypeConfig, MyStateMachine>;
/// let raft = MyRaft::new(id, config, network, log_store, state_machine).await?;
/// ```
///
/// # See Also
///
/// - [`declare_raft_types!`] macro for easy type configuration
/// - Each associated type's documentation for requirements and defaults
///
/// [`Raft`]: crate::Raft
/// [`declare_raft_types!`]: crate::declare_raft_types
#[since(version = "0.10.3", change = "removed `Entry` associated type")]
#[since(version = "0.10.3", change = "added `Timestamp` associated type")]
#[since(version = "0.10.0", change = "added `MembershipEdit` associated type")]
#[since(version = "0.10.0", change = "added `Membership` associated type")]
#[since(version = "0.10.0", change = "added `Payload` associated type")]
pub trait RaftTypeConfig:
    Sized + OptionalSend + OptionalSync + Debug + Clone + Copy + Default + Eq + PartialEq + Ord + PartialOrd + 'static
{
    /// Application-specific request data passed to the state machine.
    type D: AppData;

    /// Application-specific response data returned by the state machine.
    type R: AppDataResponse;

    /// A Raft node's ID.
    type NodeId: NodeId;

    /// Raft application level node data
    type Node: Node;

    /// Type representing a Raft term number.
    ///
    /// A term is a logical clock in Raft that is used to detect obsolete information,
    /// such as old leaders. It must be totally ordered and monotonically increasing.
    ///
    /// Common implementations are provided for standard integer types like `u64`, `i64`, etc.
    ///
    /// See: [`RaftTerm`] for the required methods.
    type Term: RaftTerm;

    /// A Leader identifier in a cluster.
    type LeaderId: RaftLeaderId<Term = Self::Term, NodeId = Self::NodeId>;

    /// Raft vote type.
    ///
    /// It represents a candidate's vote or a leader's vote that has been granted by a quorum.
    #[since(
        version = "0.10.0",
        change = "from `RaftVote<Self>` to `RaftVote<LeaderId = Self::LeaderId>`"
    )]
    type Vote: RaftVote<LeaderId = Self::LeaderId>;

    /// Cluster membership configuration type.
    ///
    /// It defines the read and write quorum rules and the roles of each node. The macro defaults to
    /// [`Membership`](crate::impls::Membership), which uses a majority for both. The
    /// `openraft-membership` crate provides `ThresholdMembership`, `WeightedMembership`,
    /// `HierarchicalMembership`, `GridMembership` and `ExplicitMembership`; a custom type
    /// implements [`RaftMembership`].
    #[since(version = "0.10.0")]
    type Membership: RaftMembership<NodeId = Self::NodeId, Node = Self::Node>;

    /// Membership operations, selected independently of the membership representation.
    ///
    /// The macro defaults to [`ChangeMembers`](crate::impls::ChangeMembers). Each membership of the
    /// `openraft-membership` crate has its own change type, such as `ThresholdChange` for
    /// `ThresholdMembership` or `WeightedChange` for `WeightedMembership`. A custom edit implements
    /// [`RaftMembershipEdit`] for the selected membership. Implement
    /// [`RaftMembershipEditOps`](crate::membership::RaftMembershipEditOps) as well to enable
    /// standard convenience operations such as [`Raft::add_learner()`](crate::Raft::add_learner);
    /// general edits do not need that capability.
    #[since(version = "0.10.0")]
    type MembershipEdit: RaftMembershipEdit<Self::Membership>;

    /// The timestamp type that log entries carry, in [`Entry::timestamp`].
    ///
    /// [`SnapshotMeta::last_timestamp`] records the greatest timestamp of the entries a snapshot
    /// includes. [`declare_raft_types!`](crate::declare_raft_types) defaults it to
    /// [`NoTimestamp`](crate::impls::NoTimestamp), which holds no time. To stamp entries, set it to
    /// a timestamp type, such as `u64` milliseconds, and install a source of that type with
    /// [`UnstartedRaft::with_timestamp_source()`].
    ///
    /// # Changing it on a running cluster
    ///
    /// Changing it from `NoTimestamp` changes the serialized form of what nodes store and send to
    /// each other:
    ///
    /// - log entries, which gain the timestamp;
    /// - [`SnapshotMeta`], which gains a fourth field, `last_timestamp`, wherever the state machine
    ///   stores it and the network sends it, the chunked v1 protocol of `openraft-legacy` included.
    ///
    /// Openraft does not convert between the two forms: while nodes of both kinds run, the
    /// application's codecs must read what the other kind writes. A format that names its fields,
    /// such as JSON, can; a positional one, such as bincode, cannot until its codecs are changed to
    /// read both forms. [Entry timestamps] describes what changes and the codec change.
    ///
    /// No behavior changes until a node installs a [`TimestampSource`], so once the codecs read
    /// both forms, the switch can be two rolling upgrades:
    ///
    /// 1. Upgrade every node to the new timestamp type, without a source. Every entry carries the
    ///    default timestamp, so the state machine sees no timestamp.
    /// 2. Restart each node with [`UnstartedRaft::with_timestamp_source()`]. Until every node has a
    ///    source, timestamps in the log can decrease: a leader without one writes the default, and
    ///    a node that starts on a log ending in such an entry does not know the greatest timestamp
    ///    before it. A state machine that keeps the greatest timestamp it applied is not affected.
    ///
    /// [`SnapshotMeta`]: crate::storage::SnapshotMeta
    /// [Entry timestamps]: crate::docs::data::entry_timestamp
    /// [`TimestampSource`]: crate::timestamp::TimestampSource
    /// [`SnapshotMeta::last_timestamp`]: crate::storage::SnapshotMeta::last_timestamp
    /// [`Entry::timestamp`]: crate::impls::Entry::timestamp
    /// [`UnstartedRaft::with_timestamp_source()`]: crate::UnstartedRaft::with_timestamp_source
    #[since(version = "0.10.3")]
    type Timestamp: RaftTimestamp;

    /// Raft log entry payload.
    ///
    /// A log entry is an [`Entry`](crate::impls::Entry) that holds its log ID and this payload;
    /// [`EntryOf<C>`](crate::type_config::alias::EntryOf) names it.
    #[since(version = "0.10.0", change = "added configurable log payload type")]
    type Payload: RaftPayload<D = Self::D, Membership = Self::Membership>;

    /// Asynchronous runtime type.
    type AsyncRuntime: AsyncRuntime;

    /// Responder type that an application attaches to a write to receive its result.
    ///
    /// The application creates a responder of this type and passes it to
    /// [`WriteRequest::responder()`], [`Raft::write_many()`] or [`Raft::client_write_ff()`].
    /// Openraft completes the responder with the result of the write. The generic parameter `T`
    /// is the type of that result; for these write APIs it is
    /// [`ClientWriteResult`](crate::raft::ClientWriteResult). The callbacks of one responder can
    /// run in different tasks: RaftCore delivers the commit notification and errors, and the state
    /// machine delivers a successful result, as the [callback context] of [`Responder`] describes.
    ///
    /// APIs that return the result of a write themselves, such as [`Raft::client_write()`] and
    /// [`Raft::change_membership()`], wait on a responder that they create internally and do not
    /// use this type.
    ///
    /// [`declare_raft_types!`](crate::declare_raft_types) defaults it to
    /// [`ProgressResponder`](crate::impls::ProgressResponder), which also reports when the write is
    /// committed. [`OneshotResponder`](crate::impls::OneshotResponder) reports only the result.
    ///
    /// [callback context]: crate::raft::responder::Responder#callback-context
    /// [`Responder`]: crate::raft::responder::Responder
    /// [`WriteRequest::responder()`]: crate::raft::WriteRequest::responder
    /// [`Raft::write_many()`]: crate::Raft::write_many
    /// [`Raft::client_write_ff()`]: crate::Raft::client_write_ff
    /// [`Raft::client_write()`]: crate::Raft::client_write
    /// [`Raft::change_membership()`]: crate::Raft::change_membership
    type Responder<T>: Responder<Self, T>
    where T: OptionalSend + 'static;

    /// Container for a batch of items that Raft handles together, such as the payloads,
    /// responders and preconditions of consecutive client writes.
    /// A custom container must follow the [`Batch` sequence contract](Batch#sequence-contract).
    ///
    /// [`declare_raft_types!`](crate::declare_raft_types) defaults it to
    /// [`InlineBatch`](crate::impls::InlineBatch), which stores a single item without heap
    /// allocation.
    type Batch<T>: Batch<T>
    where T: OptionalSend + 'static;

    /// Error wrapper type for storage, network, and membership errors.
    ///
    /// This type is used to wrap underlying errors in storage, network, and membership operations.
    /// [`declare_raft_types!`](crate::declare_raft_types) defaults it to
    /// [`BoxedErrorSource`](crate::impls::BoxedErrorSource), which boxes an
    /// [`anyerror::AnyError`].
    ///
    /// Custom implementations can provide:
    /// - Enhanced diagnostic capabilities
    /// - In-place error storage (no heap allocation)
    /// - Robustness against out-of-memory conditions
    ///
    /// See [`ErrorSource`] for the required methods.
    type ErrorSource: ErrorSource;
}

#[allow(dead_code)]
#[allow(missing_docs)]
/// Type alias for types used in `RaftTypeConfig`.
///
/// This module is always available as `openraft::type_config::alias`. The feature flag
/// [`type-alias`] also exports it as `openraft::alias`.
///
/// [`type-alias`]: crate::docs::feature_flags#feature-flag-type-alias
pub mod alias {
    use openraft_macros::since;

    use crate::RaftTypeConfig;
    use crate::async_runtime::Mpsc;
    use crate::async_runtime::Oneshot;
    use crate::async_runtime::watch;
    use crate::impls::EntryPayload;
    use crate::impls::LogId;
    use crate::membership::RaftMembership;
    use crate::raft::message::ClientWriteResult;
    use crate::storage::RaftStateMachine;
    use crate::type_config::AsyncRuntime;
    use crate::vote::RaftLeaderId;

    pub type DOf<C> = <C as RaftTypeConfig>::D;
    pub type ROf<C> = <C as RaftTypeConfig>::R;
    pub type AppDataOf<C> = <C as RaftTypeConfig>::D;
    pub type AppResponseOf<C> = <C as RaftTypeConfig>::R;
    pub type NodeIdOf<C> = <C as RaftTypeConfig>::NodeId;
    pub type NodeOf<C> = <C as RaftTypeConfig>::Node;
    pub type TermOf<C> = <C as RaftTypeConfig>::Term;
    pub type LeaderIdOf<C> = <C as RaftTypeConfig>::LeaderId;
    pub type VoteOf<C> = <C as RaftTypeConfig>::Vote;
    #[since(version = "0.10.0")]
    pub type MembershipOf<C> = <C as RaftTypeConfig>::Membership;
    #[since(version = "0.10.0")]
    pub type MembershipEditOf<C> = <C as RaftTypeConfig>::MembershipEdit;
    #[since(version = "0.10.0")]
    pub type QuorumSetOf<C> = <MembershipOf<C> as RaftMembership>::QuorumSet;
    #[since(version = "0.10.0")]
    pub type PayloadOf<C> = <C as RaftTypeConfig>::Payload;
    /// An [`Entry`](crate::impls::Entry) with the log ID and timestamp types of `C`.
    /// Its payload defaults to the configured log payload.
    #[since(version = "0.10.3", change = "added the optional payload type `P`")]
    #[since(
        version = "0.10.3",
        change = "name `Entry<CommittedLeaderIdOf<C>, PayloadOf<C>, TimestampOf<C>>`"
    )]
    pub type EntryOf<C, P = PayloadOf<C>> = crate::impls::Entry<CommittedLeaderIdOf<C>, P, TimestampOf<C>>;
    /// An [`AtLogPosition`](crate::storage::AtLogPosition) with the log ID and timestamp types of `C`.
    #[since(version = "0.10.3")]
    pub type AtLogPositionOf<C, P> = crate::storage::AtLogPosition<CommittedLeaderIdOf<C>, P, TimestampOf<C>>;
    /// The timestamp type of `C`, which the `timestamp` field of each entry holds.
    #[since(version = "0.10.3")]
    pub type TimestampOf<C> = <C as RaftTypeConfig>::Timestamp;
    pub type SnapshotDataOf<C, SM> = <SM as RaftStateMachine<C>>::SnapshotData;
    pub type AsyncRuntimeOf<C> = <C as RaftTypeConfig>::AsyncRuntime;
    pub type ResponderOf<C, T> = <C as RaftTypeConfig>::Responder<T>;
    pub type BatchOf<C, T> = <C as RaftTypeConfig>::Batch<T>;
    pub type ErrorSourceOf<C> = <C as RaftTypeConfig>::ErrorSource;
    pub type WriteResponderOf<C> = ResponderOf<C, ClientWriteResult<C>>;

    type Rt<C> = AsyncRuntimeOf<C>;

    pub type JoinErrorOf<C> = <Rt<C> as AsyncRuntime>::JoinError;
    pub type JoinHandleOf<C, T> = <Rt<C> as AsyncRuntime>::JoinHandle<T>;
    pub type SleepOf<C> = <Rt<C> as AsyncRuntime>::Sleep;
    pub type InstantOf<C> = <Rt<C> as AsyncRuntime>::Instant;
    pub type TimeoutErrorOf<C> = <Rt<C> as AsyncRuntime>::TimeoutError;
    pub type TimeoutOf<C, R, F> = <Rt<C> as AsyncRuntime>::Timeout<R, F>;

    pub type OneshotOf<C> = <Rt<C> as AsyncRuntime>::Oneshot;
    pub type OneshotSenderOf<C, T> = <OneshotOf<C> as Oneshot>::Sender<T>;
    pub type OneshotReceiverErrorOf<C> = <OneshotOf<C> as Oneshot>::ReceiverError;
    pub type OneshotReceiverOf<C, T> = <OneshotOf<C> as Oneshot>::Receiver<T>;

    pub type MpscOf<C> = <Rt<C> as AsyncRuntime>::Mpsc;

    // MPSC bounded
    type MpscB<C> = MpscOf<C>;

    pub type MpscSenderOf<C, T> = <MpscB<C> as Mpsc>::Sender<T>;
    pub type MpscReceiverOf<C, T> = <MpscB<C> as Mpsc>::Receiver<T>;
    pub type MpscWeakSenderOf<C, T> = <MpscB<C> as Mpsc>::WeakSender<T>;

    pub type WatchOf<C> = <Rt<C> as AsyncRuntime>::Watch;
    pub type WatchSenderOf<C, T> = <WatchOf<C> as watch::Watch>::Sender<T>;
    pub type WatchReceiverOf<C, T> = <WatchOf<C> as watch::Watch>::Receiver<T>;

    pub type MutexOf<C, T> = <Rt<C> as AsyncRuntime>::Mutex<T>;

    #[since(version = "0.10.1")]
    pub type CancelHandleOf<C> = crate::async_runtime::CancelHandle<Rt<C>>;

    // Usually used types
    pub type LogIdOf<C> = LogId<CommittedLeaderIdOf<C>>;
    pub type CommittedLeaderIdOf<C> = <LeaderIdOf<C> as RaftLeaderId>::Committed;
    pub(crate) type RefLogIdOf<'a, C> = crate::log_id::ref_log_id::RefLogId<'a, CommittedLeaderIdOf<C>>;
    pub type EntryPayloadOf<C> = EntryPayload<DOf<C>, MembershipOf<C>>;
    #[since(version = "0.10.3", change = "deprecated, use `EntryOf`")]
    #[since(version = "0.10.0", change = "use configured payload type")]
    #[deprecated(since = "0.10.3", note = "use `EntryOf` instead")]
    pub type DefaultEntryOf<C> = EntryOf<C>;
    pub type StoredMembershipOf<C> = crate::StoredMembership<CommittedLeaderIdOf<C>, MembershipOf<C>>;
    pub type SnapshotSignatureOf<C> = crate::storage::SnapshotSignature<CommittedLeaderIdOf<C>>;
    pub type SnapshotMetaOf<C> = crate::storage::SnapshotMeta<CommittedLeaderIdOf<C>, MembershipOf<C>, TimestampOf<C>>;
    pub type SnapshotOf<C, SD> = crate::storage::Snapshot<CommittedLeaderIdOf<C>, MembershipOf<C>, SD, TimestampOf<C>>;
    pub type SmSnapshotOf<C, SM> = SnapshotOf<C, SnapshotDataOf<C, SM>>;
    pub type MembershipStateOf<C> = crate::MembershipState<CommittedLeaderIdOf<C>, MembershipOf<C>>;
    pub type ChangeMembershipErrorOf<C> =
        crate::errors::ChangeMembershipError<CommittedLeaderIdOf<C>, NodeIdOf<C>, ErrorSourceOf<C>>;
    pub type InProgressOf<C> = crate::errors::InProgress<CommittedLeaderIdOf<C>>;
    pub type SerdeInstantOf<C> = crate::metrics::SerdeInstant<InstantOf<C>>;

    // Projections from a LeaderId type (LID: RaftLeaderId)
    pub(crate) type LeaderTerm<LID> = <LID as RaftLeaderId>::Term;
    pub(crate) type LeaderNodeId<LID> = <LID as RaftLeaderId>::NodeId;
    pub(crate) type LeaderCommitted<LID> = <LID as RaftLeaderId>::Committed;

    // Internal vote types parameterized by C
    pub(crate) type CommittedVoteOf<C> = crate::vote::committed::CommittedVote<LeaderIdOf<C>>;
    pub(crate) type UncommittedVoteOf<C> = crate::vote::non_committed::UncommittedVote<LeaderIdOf<C>>;

    pub type LogIdListOf<C> = crate::engine::log_id_list::LogIdList<CommittedLeaderIdOf<C>>;
}
