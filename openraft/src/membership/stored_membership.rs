use std::collections::BTreeSet;
use std::fmt;
use std::io;

use display_more::DisplayOptionExt;
use openraft_macros::since;

use crate::Membership;
use crate::log_id::LogId;
use crate::membership::RaftMembership;
use crate::membership::RaftMembershipExt;
use crate::node::Node;
use crate::node::NodeId;
use crate::quorum::QuorumSet;
use crate::storage::AtLogPosition;
use crate::timestamp::RaftTimestamp;
use crate::vote::RaftCommittedLeaderId;

/// A membership configuration and its optional log ID, without a timestamp.
///
/// Deprecated metrics fields and older snapshot formats use this type. Use [`AtLogPosition`]
/// when the membership entry's timestamp is needed. The default represents an uninitialized
/// membership.
#[since(
    version = "0.10.3",
    change = "`is_quorum()` accepts no candidate set when the membership has no config"
)]
#[since(
    version = "0.10.0",
    change = "from `StoredMembership<C>` to `StoredMembership<CLID, Mem>`"
)]
#[since(version = "0.8.0")]
#[derive(Clone, Debug)]
#[derive(PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub struct StoredMembership<CLID, Mem>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
{
    /// The id of the log that stores this membership config
    log_id: Option<LogId<CLID>>,

    /// Membership config
    membership: Mem,
}

impl<CLID, Mem> Default for StoredMembership<CLID, Mem>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
{
    fn default() -> Self {
        Self {
            log_id: None,
            membership: Mem::default(),
        }
    }
}

impl<CLID, Mem> StoredMembership<CLID, Mem>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
{
    /// Create a new StoredMembership with the given log ID and membership configuration.
    pub fn new(log_id: Option<LogId<CLID>>, membership: Mem) -> Self {
        Self { log_id, membership }
    }

    /// Pair this membership with the timestamp of its log entry.
    ///
    /// Returns `None` for uninitialized membership and [`io::ErrorKind::InvalidData`] for a
    /// non-default membership without a log ID.
    #[since(version = "0.10.3")]
    pub fn try_into_entry<T>(self, timestamp: T) -> io::Result<Option<AtLogPosition<CLID, Mem, T>>>
    where T: RaftTimestamp {
        match self.log_id {
            Some(log_id) => Ok(Some(AtLogPosition {
                log_id,
                payload: self.membership,
                timestamp,
            })),
            None if self.membership == Mem::default() => Ok(None),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "non-default membership is missing its log ID",
            )),
        }
    }

    /// Get the log ID at which this membership was stored.
    pub fn log_id(&self) -> &Option<LogId<CLID>> {
        &self.log_id
    }

    /// Get the membership configuration.
    pub fn membership(&self) -> &Mem {
        &self.membership
    }

    /// Returns every ID in the read or the write quorum set, once and in ascending order.
    ///
    /// The quorum sets are the membership's [`read_quorum_set()`] and [`write_quorum_set()`].
    /// Learners and campaigners outside both quorum sets are not included.
    ///
    /// When the two quorum sets differ, an included ID may be in the read quorum set only, so it
    /// does not count toward a write quorum. Inclusion also does not show that the node may
    /// campaign: that takes [`NodeRole::Campaigner`], which a voter may lack. For a decision that
    /// depends on a role, use the role information and quorum rules of
    /// [`membership()`](Self::membership), such as the [`NodeRef`] that
    /// [`RaftMembership::get_node()`] returns.
    ///
    /// [`read_quorum_set()`]: RaftMembership::read_quorum_set
    /// [`write_quorum_set()`]: RaftMembership::write_quorum_set
    /// [`NodeRef`]: crate::membership::NodeRef
    /// [`NodeRole::Campaigner`]: crate::membership::NodeRole::Campaigner
    pub fn voter_ids(&self) -> impl Iterator<Item = Mem::NodeId> {
        self.membership.voter_ids()
    }

    /// Returns the metadata of node `node_id`, or `None` if the membership does not know it.
    ///
    /// The membership knows every node whose ID [`RaftMembership::node_ids()`] lists, whatever
    /// its roles. In a [`Membership`], every known node is a voter or a learner, but another
    /// [`RaftMembership`] may also know a campaigner outside both quorum sets, or a node with no
    /// capability. So a `Some` does not tell whether the node is a voter or a learner. For the
    /// node's capabilities and voter flags, call [`RaftMembership::get_node()`] on
    /// [`membership()`](Self::membership): the [`NodeRef`] it returns holds them.
    ///
    /// [`NodeRef`]: crate::membership::NodeRef
    #[since(version = "0.10.0")]
    pub fn get_node(&self, node_id: &Mem::NodeId) -> Option<&Mem::Node> {
        let node_ref = self.membership.get_node(node_id)?;
        Some(node_ref.node)
    }
}

impl<CLID, NID, N> StoredMembership<CLID, Membership<NID, N>>
where
    CLID: RaftCommittedLeaderId,
    NID: NodeId,
    N: Node,
{
    /// Get an iterator over all nodes (ID and node information).
    pub fn nodes(&self) -> impl Iterator<Item = (&NID, &N)> {
        self.membership.nodes()
    }

    /// Returns reference to the joint config.
    ///
    /// Membership is defined by a joint of multiple configs.
    /// Each config is a set of node-id.
    #[since(version = "0.10.0")]
    pub fn get_joint_config(&self) -> &Vec<BTreeSet<NID>> {
        self.membership.get_joint_config()
    }
}

impl<CLID, Mem> fmt::Display for StoredMembership<CLID, Mem>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{log_id:{}, {}}}", self.log_id.display(), self.membership)
    }
}

/// Implement node-id joint quorum set.
impl<CLID, NID, N> QuorumSet for StoredMembership<CLID, Membership<NID, N>>
where
    CLID: RaftCommittedLeaderId,
    NID: NodeId,
    N: Node,
{
    type Id = NID;
    type Iter = std::collections::btree_set::IntoIter<NID>;

    fn is_quorum<'a, I: Iterator<Item = &'a NID> + Clone>(&self, ids: I) -> bool {
        self.membership.is_quorum(ids)
    }

    fn ids(&self) -> Self::Iter {
        self.membership.ids()
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use maplit::btreeset;

    use super::StoredMembership;
    use crate::engine::testing::UtClid;
    use crate::impls::Membership;

    #[test]
    fn non_default_membership_requires_a_log_id() {
        tracing::info!(voter = 1, "--- non-default membership without a log ID is invalid");
        {
            let membership = Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1}], []);
            let stored = StoredMembership::<UtClid, _>::new(None, membership);
            assert_eq!(
                io::ErrorKind::InvalidData,
                stored.try_into_entry(7_u64).unwrap_err().kind()
            );
        }
    }
}
