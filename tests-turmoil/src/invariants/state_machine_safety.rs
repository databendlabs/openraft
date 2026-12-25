//! State Machine Safety (Paper §3.6.3):
//!
//! > If a server has applied a log entry at a given index to its state machine,
//! > no other server will ever apply a different log entry for the same index.
//!
//! The state machine exposes its current key-value data and stored membership,
//! not per-index state. We can therefore check that:
//!
//! > Two nodes whose `last_applied` **log id** is identical must have identical
//! > key-value data and stored membership (including its log ID).
//!
//! Same index but different `CLeaderId` at `last_applied` is *also* a
//! violation, but it is an implied consequence of Log Matching, so the Log
//! Matching check is the one that reports it.

use super::violation::InvariantViolation;
use crate::cluster::FullNodeSnapshot;
use crate::typ::NodeId;

/// Compare two nodes' data and stored membership at exactly the same applied log ID.
pub fn check(a: &(NodeId, FullNodeSnapshot), b: &(NodeId, FullNodeSnapshot), violations: &mut Vec<InvariantViolation>) {
    let (id_a, s_a) = a;
    let (id_b, s_b) = b;

    let (Some(applied_a), Some(applied_b)) = (s_a.sm.last_applied_log_id(), s_b.sm.last_applied_log_id()) else {
        return;
    };

    // Comparable only when both have applied to *exactly* the same log id.
    // (Same-index/different-leader is caught by log_matching.)
    if applied_a != applied_b {
        return;
    }

    let data_differs = s_a.sm.data != s_b.sm.data;
    let membership_differs = s_a.sm.last_membership != s_b.sm.last_membership;
    let component = match (data_differs, membership_differs) {
        (false, false) => return,
        (true, false) => "key-value data",
        (false, true) => "stored membership",
        (true, true) => "key-value data and stored membership",
    };

    violations.push(InvariantViolation::StateMachineDivergence {
        index: applied_a.index(),
        nodes: vec![*id_a, *id_b],
        component,
    });
}
