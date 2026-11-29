use std::fmt::Debug;
use std::fmt::Display;

use openraft_macros::since;

use crate::NodeId;
use crate::base::OptionalFeatures;
use crate::vote::RaftCommittedLeaderId;
use crate::vote::RaftTerm;

/// A Leader identifier in an OpenRaft cluster.
///
/// In OpenRaft, a `LeaderId` represents either:
/// - A granted leader that received votes from a quorum (a `Leader` in standard Raft)
/// - A non-granted leader, i.e., candidate (a `Candidate` in standard Raft)
///
/// The identity of the leader remains the same in both cases. Whether it is granted by a quorum
/// is determined by the `committed` field in [`Vote`].
///
/// # Ordering
///
/// A leader ID must implement `PartialOrd<Self>` and `PartialOrd<Self::Committed>`. It may also
/// implement `Ord`, but this trait does not require it. The reverse cross-type comparison,
/// `PartialOrd<Self>` for `Self::Committed`, is optional.
///
/// Openraft provides two ordering models:
///
/// - **Standard** ([`leader_id_std::LeaderId`]): IDs are partially ordered. IDs with the same term
///   but different node IDs are incomparable, so neither can overwrite the other. The committed ID
///   wraps the term and supports the optional reverse comparison.
/// - **Advanced** ([`leader_id_adv::LeaderId`]): IDs are totally ordered by `(term, node_id)`. This
///   implementation derives `Ord` and sets [`TOTALLY_ORDERED`](Self::TOTALLY_ORDERED) to `true`.
///
/// [`Vote`]: crate::vote::Vote
/// [`leader_id_adv::LeaderId`]: crate::impls::leader_id_adv::LeaderId
/// [`leader_id_std::LeaderId`]: crate::impls::leader_id_std::LeaderId
pub trait RaftLeaderId
where
    Self: OptionalFeatures + PartialOrd + Eq + Clone + Debug + Display + 'static,
    Self: PartialOrd<Self::Committed>,
{
    /// The term type used by this leader ID.
    type Term: RaftTerm;

    /// The node ID type used by this leader ID.
    type NodeId: NodeId;

    /// The committed version of this leader ID.
    ///
    /// A simple implementation of this trait would return `Self` as the committed version.
    type Committed: RaftCommittedLeaderId;

    /// Whether any two leader IDs are comparable.
    ///
    /// With totally ordered leader IDs, a candidate wins an election with a read quorum alone.
    /// Otherwise it needs a vote set that is both a read quorum and a write quorum. See
    /// [election quorum](crate::docs::protocol::election_quorum).
    ///
    /// Set it to `true` only if `partial_cmp()` returns `Some` for any two leader IDs.
    #[since(version = "0.10.0")]
    const TOTALLY_ORDERED: bool = false;

    /// Create a new leader ID for the given term and node.
    fn new(term: Self::Term, node_id: Self::NodeId) -> Self;

    /// Get the term number of this leader
    fn term(&self) -> Self::Term;

    /// Get the node ID of this leader
    fn node_id(&self) -> &Self::NodeId;

    /// Convert this leader ID to a committed leader ID.
    ///
    /// This is used when it has been granted by a quorum.
    fn to_committed(&self) -> Self::Committed;

    /// Reconstruct a vote when durable applied state is ahead of the saved vote.
    ///
    /// Return the leader ID and commitment flag for a vote at or above the quorum-granted
    /// leader identified by `committed`. Do not invent an elected leader when `committed`
    /// does not identify the node. The default returns `None`, causing startup to report
    /// a storage error if the saved vote needs repair.
    #[since(version = "0.10.3")]
    fn recover_vote(_committed: &Self::Committed, _local_id: Option<&Self::NodeId>) -> Option<(Self, bool)> {
        None
    }
}

/// Extension methods for [`RaftLeaderId`].
///
/// This trait is implemented for all types that implement [`RaftLeaderId`].
pub trait RaftLeaderIdExt: RaftLeaderId {
    /// Create a LeaderId with default Term and specified Node ID
    fn new_with_default_term(node_id: Self::NodeId) -> Self {
        Self::new(Self::Term::default(), node_id)
    }

    /// Create a new committed leader ID.
    fn new_committed(term: Self::Term, node_id: Self::NodeId) -> Self::Committed {
        Self::new(term, node_id).to_committed()
    }

    /// Get the node ID of this leader as an owned value.
    fn to_node_id(&self) -> Self::NodeId {
        self.node_id().clone()
    }
}

impl<T> RaftLeaderIdExt for T where T: RaftLeaderId {}
