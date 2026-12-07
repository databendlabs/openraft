//! Election Safety (Paper §3.6.3): at most one leader per [`CLeaderId`].
//!
//! - In standard Raft (`leader_id_std`) `CLeaderId == term`, so this reduces to the textbook "at
//!   most one leader per term".
//! - In `leader_id_adv` mode (openraft's default) `CLeaderId == (term, node_id)`, so two nodes
//!   leading in the same term with different `node_id`s is legitimate and not flagged.

use std::collections::BTreeMap;

use openraft::vote::RaftLeaderId;

use super::CLeaderId;
use super::violation::InvariantViolation;
use crate::cluster::FullNodeSnapshot;
use crate::typ::NodeId;

/// Keep the first node observed as leader for each committed leader ID.
/// Report other nodes claiming that ID, even when the first node is absent.
#[openraft::macros::since(version = "0.10.3", change = "Check election witnesses across ticks")]
pub fn check(
    snapshots: &[(NodeId, FullNodeSnapshot)],
    first_leaders: &mut BTreeMap<CLeaderId, NodeId>,
    violations: &mut Vec<InvariantViolation>,
) {
    let mut conflicts = BTreeMap::new();

    for (node_id, s) in snapshots {
        if !s.raft.state.is_leader() {
            continue;
        }

        let leader_id = s.raft.vote.leader_id().to_committed();
        let first = *first_leaders.entry(leader_id).or_insert(*node_id);
        if first != *node_id {
            let nodes = conflicts.entry(leader_id).or_insert_with(|| vec![first]);
            if !nodes.contains(node_id) {
                nodes.push(*node_id);
            }
        }
    }

    for (leader_id, nodes) in conflicts {
        violations.push(InvariantViolation::DuplicateLeader { leader_id, nodes });
    }
}
