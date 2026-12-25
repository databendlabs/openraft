//! Unit tests for the invariant checkers.
//!
//! Each test constructs a handful of [`FullNodeSnapshot`]s by hand, feeds them
//! to the relevant checker, and asserts which violation variants (if any)
//! pop out. Using the public [`InvariantChecker::check`] entry point keeps the
//! tests close to the real call site, while the helpers keep the fixtures
//! readable.

use std::collections::BTreeSet;
use std::sync::Arc;

use openraft::EntryPayload;
use openraft::alias::AtLogPositionOf;
use openraft::alias::LogIdListOf;
use openraft::metrics::RaftMetrics;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::type_config::TypeConfigExt;
use openraft::vote::RaftLeaderId;

use super::CLeaderId;
use super::DurableLogIds;
use super::InvariantChecker;
use super::InvariantViolation;
use crate::cluster::ClusterState;
use crate::cluster::FullNodeSnapshot;
use crate::storage_model::StorageModel;
use crate::store::LogStore;
use crate::store::StateMachineData;
use crate::typ::Entry;
use crate::typ::LogId;
use crate::typ::NodeId;
use crate::typ::TypeConfig;
use crate::typ::Vote;

// --- Fixture builders ---------------------------------------------------

fn clid(term: u64, node_id: NodeId) -> CLeaderId {
    openraft::impls::leader_id_adv::LeaderId::new(term, node_id)
}

fn log_id(term: u64, node_id: NodeId, index: u64) -> LogId {
    LogId::new(clid(term, node_id), index)
}

/// A mutable builder that defaults every snapshot field to a safe "empty"
/// value and lets individual tests override just the ones they care about.
struct SnapshotBuilder {
    node_id: NodeId,
    term: u64,
    vote_leader: (u64, NodeId),
    vote_committed: bool,
    state: openraft::ServerState,
    last_log_index: Option<u64>,
    committed: Option<LogId>,
    cluster_committed: Option<LogId>,
    last_applied: Option<LogId>,
    snapshot: Option<LogId>,
    purged: Option<LogId>,
    log_entries: Vec<LogId>,
    membership_log_id: Option<LogId>,
    membership: Vec<Vec<NodeId>>,
    sm_last_applied: Option<LogId>,
    sm_data: std::collections::BTreeMap<String, crate::store::ValueMeta>,
}

impl SnapshotBuilder {
    fn new(node_id: NodeId) -> Self {
        Self {
            node_id,
            term: 0,
            vote_leader: (0, node_id),
            vote_committed: false,
            state: openraft::ServerState::Follower,
            last_log_index: None,
            committed: None,
            cluster_committed: None,
            last_applied: None,
            snapshot: None,
            purged: None,
            log_entries: Vec::new(),
            membership_log_id: None,
            membership: Vec::new(),
            sm_last_applied: None,
            sm_data: std::collections::BTreeMap::new(),
        }
    }

    fn term(mut self, t: u64) -> Self {
        self.term = t;
        self
    }

    fn leader(mut self, leader_term: u64, leader_id: NodeId, committed: bool) -> Self {
        self.vote_leader = (leader_term, leader_id);
        self.vote_committed = committed;
        self
    }

    fn state(mut self, s: openraft::ServerState) -> Self {
        self.state = s;
        self
    }

    fn committed(mut self, lid: LogId) -> Self {
        self.committed = Some(lid);
        self.last_log_index = Some(lid.index().max(self.last_log_index.unwrap_or(0)));
        self
    }

    fn cluster_committed(mut self, lid: LogId) -> Self {
        self.cluster_committed = Some(lid);
        self
    }

    fn applied(mut self, lid: LogId) -> Self {
        self.last_applied = Some(lid);
        self.sm_last_applied = Some(lid);
        self
    }

    fn snapshot(mut self, lid: LogId) -> Self {
        self.snapshot = Some(lid);
        self.last_log_index = Some(lid.index().max(self.last_log_index.unwrap_or(0)));
        self
    }

    fn purged(mut self, lid: LogId) -> Self {
        self.purged = Some(lid);
        self
    }

    fn log_entries(mut self, entries: impl IntoIterator<Item = LogId>) -> Self {
        self.log_entries = entries.into_iter().collect();
        if let Some(last) = self.log_entries.last() {
            self.last_log_index = Some(last.index());
        }
        self
    }

    fn membership_voters(mut self, voter_sets: Vec<Vec<NodeId>>) -> Self {
        self.membership = voter_sets;
        self
    }

    fn membership_log_id(mut self, lid: LogId) -> Self {
        self.membership_log_id = Some(lid);
        self
    }

    fn sm_data(mut self, k: &str, v: &str) -> Self {
        self.sm_data.insert(k.into(), crate::store::ValueMeta {
            value: v.into(),
            serial: 0,
            log_id: log_id(1, 1, 1),
        });
        self
    }

    fn sm_key_at(mut self, k: &str, lid: LogId) -> Self {
        self.sm_data.insert(k.into(), crate::store::ValueMeta {
            value: format!("v-{k}"),
            serial: 0,
            log_id: lid,
        });
        self
    }

    fn build(self) -> (NodeId, FullNodeSnapshot) {
        let mut raft = RaftMetrics::<TypeConfig>::new_initial(self.node_id);
        raft.current_term = self.term;
        let mut vote = Vote::new(self.vote_leader.0, self.vote_leader.1);
        if self.vote_committed {
            vote = Vote::new_committed(self.vote_leader.0, self.vote_leader.1);
        }
        raft.vote = vote;
        raft.state = self.state;
        raft.last_log_index = self.last_log_index;
        raft.local_committed = self.committed;
        raft.cluster_committed = self.cluster_committed;
        raft.last_applied = self.last_applied;
        raft.snapshot = self.snapshot;
        raft.purged = self.purged;
        raft.log_id_list = LogIdListOf::<TypeConfig>::new(self.purged, self.log_entries);

        if !self.membership.is_empty() {
            let sets: Vec<std::collections::BTreeSet<NodeId>> =
                self.membership.into_iter().map(|v| v.into_iter().collect()).collect();
            let mem = crate::typ::majority_membership(sets, Vec::new());
            let id = self.membership_log_id.unwrap_or_else(|| log_id(1, 1, 0));
            raft.membership.last = Some(Arc::new(AtLogPositionOf::<TypeConfig, _>::new(id, mem)));
        }

        let sm = StateMachineData {
            last_applied: self.sm_last_applied.map(|id| AtLogPositionOf::<TypeConfig, ()>::new(id, ())),
            last_membership: None,
            data: self.sm_data,
        };

        (self.node_id, FullNodeSnapshot { raft, sm })
    }
}

fn check(snapshots: &[(NodeId, FullNodeSnapshot)]) -> Vec<InvariantViolation> {
    InvariantChecker::default().check(snapshots).violations
}

fn durable_logs(snapshots: &[(NodeId, FullNodeSnapshot)]) -> DurableLogIds {
    snapshots.iter().map(|(id, s)| (*id, s.raft.log_id_list.clone())).collect()
}

fn check_with_durable_logs(
    snapshots: &[(NodeId, FullNodeSnapshot)],
    durable_logs: &DurableLogIds,
) -> Vec<InvariantViolation> {
    InvariantChecker::default().check_with_durable_logs(snapshots, durable_logs).violations
}

// --- Helpers for assertions --------------------------------------------

macro_rules! assert_variant {
    ($violations:expr, $pat:pat) => {
        assert!(
            $violations.iter().any(|v| matches!(v, $pat)),
            "expected violation matching {}, got: {:?}",
            stringify!($pat),
            $violations
        );
    };
}

macro_rules! assert_no_violations {
    ($violations:expr) => {
        assert!(
            $violations.is_empty(),
            "expected no violations, got: {:?}",
            $violations
        );
    };
}

// --- Tests --------------------------------------------------------------

#[test]
fn happy_path_no_violations() {
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(2)
            .leader(2, 1, true)
            .state(openraft::ServerState::Leader)
            .log_entries([log_id(1, 1, 1), log_id(2, 1, 2)])
            .committed(log_id(2, 1, 2))
            .applied(log_id(2, 1, 2))
            .membership_voters(vec![vec![1, 2, 3]])
            .build(),
        SnapshotBuilder::new(2)
            .term(2)
            .leader(2, 1, true)
            .state(openraft::ServerState::Follower)
            .log_entries([log_id(1, 1, 1), log_id(2, 1, 2)])
            .committed(log_id(2, 1, 2))
            .applied(log_id(2, 1, 2))
            .membership_voters(vec![vec![1, 2, 3]])
            .build(),
        SnapshotBuilder::new(3)
            .term(2)
            .leader(2, 1, true)
            .state(openraft::ServerState::Follower)
            .log_entries([log_id(1, 1, 1), log_id(2, 1, 2)])
            .committed(log_id(2, 1, 2))
            .applied(log_id(2, 1, 2))
            .membership_voters(vec![vec![1, 2, 3]])
            .build(),
    ];

    assert_no_violations!(check(&snaps));
}

#[test]
fn election_safety_duplicate_leader() {
    // Two nodes both claim leader with *identical* (term, node_id)
    // — that's a DuplicateLeader even in adv-mode.
    let snaps = vec![
        SnapshotBuilder::new(1).term(5).leader(5, 1, true).state(openraft::ServerState::Leader).build(),
        SnapshotBuilder::new(2)
            .term(5)
            .leader(5, 1, true) // impersonating node 1
            .state(openraft::ServerState::Leader)
            .build(),
    ];

    let violations = check(&snaps);
    assert_variant!(violations, InvariantViolation::DuplicateLeader { .. });
}

#[test]
fn election_safety_duplicate_leader_across_ticks_and_restart() {
    let mut checker = InvariantChecker::default();
    let first_leader =
        [SnapshotBuilder::new(1).term(5).leader(5, 1, true).state(openraft::ServerState::Leader).build()];

    tracing::info!(
        node = 1,
        term = 5,
        "Record the first leader and accept another sighting of it"
    );
    {
        assert_no_violations!(checker.check(&first_leader).violations);
        assert_no_violations!(checker.check(&first_leader).violations);
    }

    tracing::info!(node = 1, "Crash the first leader so it is no longer observed");
    {
        checker.on_node_crash(1);
        assert_no_violations!(checker.check(&[]).violations);
    }

    tracing::info!(
        node = 2,
        term = 5,
        "Reject a different node claiming the absent leader's identity"
    );
    {
        let second_leader =
            [SnapshotBuilder::new(2).term(5).leader(5, 1, true).state(openraft::ServerState::Leader).build()];
        let result = checker.check(&second_leader);
        match result.violations.as_slice() {
            [InvariantViolation::DuplicateLeader { leader_id, nodes }] => {
                assert_eq!(*leader_id, clid(5, 1));
                assert_eq!(nodes, &[1, 2]);
            }
            violations => panic!("expected one duplicate leader violation: {violations:?}"),
        }
    }

    tracing::info!(
        node = 1,
        term = 5,
        "The conflicting claim did not replace the first witness"
    );
    {
        assert_no_violations!(checker.check(&first_leader).violations);
    }
}

#[test]
fn election_safety_adv_mode_same_term_different_node_id_ok() {
    // In adv-mode, (term=5, node_id=1) and (term=5, node_id=2) are legitimate
    // — multiple leaders in the same term, distinguished by node_id.
    let snaps = vec![
        SnapshotBuilder::new(1).term(5).leader(5, 1, true).state(openraft::ServerState::Leader).build(),
        SnapshotBuilder::new(2).term(5).leader(5, 2, true).state(openraft::ServerState::Leader).build(),
    ];

    let violations = check(&snaps);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::DuplicateLeader { .. })),
        "adv-mode same-term different-node_id must not be flagged as DuplicateLeader: {violations:?}"
    );
}

#[test]
fn log_matching_committed_divergence() {
    // Both nodes have index 2 committed, but with different leader ids.
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(2)
            .log_entries([log_id(1, 1, 1), log_id(1, 1, 2)])
            .committed(log_id(1, 1, 2))
            .build(),
        SnapshotBuilder::new(2)
            .term(2)
            .log_entries([log_id(1, 1, 1), log_id(2, 2, 2)])
            .committed(log_id(2, 2, 2))
            .build(),
    ];

    let violations = check(&snaps);
    assert_variant!(violations, InvariantViolation::LogDivergence { index: 2, .. });
}

#[test]
fn log_matching_requires_both_nodes_to_commit_index_zero() {
    let a = log_id(1, 1, 0);
    let b = log_id(2, 2, 0);
    let mut snaps = [
        SnapshotBuilder::new(1).term(2).log_entries([a]).build(),
        SnapshotBuilder::new(2).term(2).log_entries([b]).build(),
    ];

    tracing::info!(index = 0, "Allow different entries when neither node has committed");
    {
        assert_no_violations!(check(&snaps));
    }

    tracing::info!(
        node = 1,
        index = 0,
        "One commit still leaves no shared committed prefix"
    );
    {
        snaps[0].1.raft.local_committed = Some(a);
        assert_no_violations!(check(&snaps));
    }

    tracing::info!(node = 2, index = 0, "Report divergence once both nodes have committed");
    {
        snaps[1].1.raft.local_committed = Some(b);
        let violations = check(&snaps);
        assert_variant!(violations, InvariantViolation::LogDivergence { index: 0, .. });
    }
}

#[test]
fn log_matching_checks_at_purged_boundary() {
    // Regression test for the bug this refactor fixes.
    //
    // Node 1 has purged up to idx 1 with leader id (1,1); node 2 reports a
    // divergent (2,2) at idx 1. The old code started at `purged.index + 1`
    // and missed this — the new code includes the purged entry.
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(2)
            .log_entries([log_id(1, 1, 1)])
            .purged(log_id(1, 1, 1))
            .committed(log_id(1, 1, 1))
            .build(),
        SnapshotBuilder::new(2).term(2).log_entries([log_id(2, 2, 1)]).committed(log_id(2, 2, 1)).build(),
    ];

    let violations = check(&snaps);
    assert_variant!(violations, InvariantViolation::LogDivergence { index: 1, .. });
}

#[test]
fn log_matching_ignores_unwitnessed_snapshot_prefix() {
    let compacted = log_id(1, 1, 10);
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(2)
            .snapshot(compacted)
            .purged(compacted)
            .committed(compacted)
            .applied(compacted)
            .build(),
        SnapshotBuilder::new(2).log_entries([log_id(2, 2, 5), compacted]).committed(compacted).build(),
    ];

    let violations = check(&snaps);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::LogDivergence { .. })),
        "unwitnessed snapshot prefix must not be treated as comparable log evidence: {violations:?}"
    );
}

#[test]
fn leader_completeness_violation_missing_committed() {
    // Node 1 was elected with leader_id = (1,1) and committed idx 1.
    // Node 2 is now elected with leader_id = (2,2) but is missing idx 1.
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(1)
            .leader(1, 1, true)
            .log_entries([log_id(1, 1, 1)])
            .committed(log_id(1, 1, 1))
            .cluster_committed(log_id(1, 1, 1))
            .build(),
        SnapshotBuilder::new(2)
            .term(2)
            .leader(2, 2, true)
            .state(openraft::ServerState::Leader)
            // Intentionally missing idx 1 in log_entries.
            .build(),
    ];

    let violations = check(&snaps);
    assert_variant!(violations, InvariantViolation::LeaderMissingCommitted {
        missing_index: 1,
        ..
    });
}

#[test]
fn leader_completeness_reports_missing_index_zero_without_purge() {
    tracing::info!(
        leader = 2,
        index = 0,
        "Check a later leader missing a committed entry without purging"
    );
    {
        let entry = log_id(1, 1, 0);
        let snaps = [
            SnapshotBuilder::new(1)
                .term(1)
                .leader(1, 1, true)
                .log_entries([entry])
                .committed(entry)
                .cluster_committed(entry)
                .build(),
            SnapshotBuilder::new(2).term(2).leader(2, 2, true).state(openraft::ServerState::Leader).build(),
        ];

        let violations = check(&snaps);
        assert_variant!(violations, InvariantViolation::LeaderMissingCommitted {
            leader: 2,
            missing_index: 0,
            ..
        });
    }
}

#[test]
fn leader_completeness_accepts_snapshot_covered_prefix() {
    let compacted = log_id(2, 2, 10);
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(1)
            .leader(1, 1, true)
            .log_entries([log_id(1, 1, 5)])
            .committed(log_id(1, 1, 5))
            .cluster_committed(log_id(1, 1, 5))
            .build(),
        SnapshotBuilder::new(2)
            .term(2)
            .leader(2, 2, true)
            .state(openraft::ServerState::Leader)
            .snapshot(compacted)
            .purged(compacted)
            .committed(compacted)
            .applied(compacted)
            .build(),
    ];

    let violations = check(&snaps);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::LeaderMissingCommitted { .. })),
        "leader snapshot-covered prefix must satisfy LeaderCompleteness: {violations:?}"
    );
}

#[test]
fn leader_completeness_attributes_inherited_entry_to_committing_leader() {
    let entry = log_id(2, 4, 1);
    let frontier = log_id(3, 5, 2);
    tracing::info!(%entry, %frontier, "A later leader commits an entry its author never committed");
    {
        let snaps = [
            SnapshotBuilder::new(5)
                .term(3)
                .leader(3, 5, true)
                .state(openraft::ServerState::Leader)
                .log_entries([entry, frontier])
                .committed(frontier)
                .cluster_committed(frontier)
                .build(),
            SnapshotBuilder::new(7)
                .term(2)
                .leader(2, 7, true)
                .state(openraft::ServerState::Leader)
                .log_entries([log_id(2, 7, 1)])
                .build(),
            SnapshotBuilder::new(2)
                .term(3)
                .leader(3, 5, true)
                .log_entries([entry])
                .committed(entry)
                .cluster_committed(frontier)
                .build(),
        ];

        assert_no_violations!(check(&snaps));
    }
}

#[test]
fn leader_completeness_keeps_earliest_commit_evidence() {
    let mut checker = InvariantChecker::default();
    let entry = log_id(2, 4, 1);
    tracing::info!(%entry, "Witness a direct commit before the committing leader goes offline");
    {
        let snaps = [SnapshotBuilder::new(4)
            .term(2)
            .leader(2, 4, true)
            .log_entries([entry])
            .committed(entry)
            .cluster_committed(entry)
            .build()];
        assert_no_violations!(checker.check(&snaps).violations);
    }

    let frontier = log_id(3, 5, 2);
    tracing::info!(%entry, %frontier, "Re-observing the prefix does not excuse a higher leader missing it");
    {
        let snaps = [
            SnapshotBuilder::new(5)
                .term(3)
                .leader(3, 5, true)
                .log_entries([entry, frontier])
                .committed(frontier)
                .cluster_committed(frontier)
                .build(),
            SnapshotBuilder::new(7).term(2).leader(2, 7, true).log_entries([log_id(2, 7, 1)]).build(),
        ];

        let violations = checker.check(&snaps).violations;
        assert_variant!(violations, InvariantViolation::LeaderMissingCommitted {
            leader: 7,
            missing_index: 1,
            committed_by: CLeaderId { term: 2, node_id: 4 },
            ..
        });
    }
}

#[test]
fn leader_completeness_requires_matching_commit_frontier_to_read_prefix() {
    let frontier = log_id(2, 2, 2);
    tracing::info!(%frontier, "A commit notification can precede replication of its log");
    {
        let snaps = [
            SnapshotBuilder::new(1)
                .term(2)
                .leader(2, 2, true)
                .log_entries([log_id(1, 1, 1), log_id(1, 1, 2)])
                .cluster_committed(frontier)
                .build(),
            SnapshotBuilder::new(3).term(3).leader(3, 3, true).log_entries([log_id(2, 2, 1), frontier]).build(),
        ];

        assert_no_violations!(check(&snaps));
    }
}

#[test]
fn state_machine_safety_divergence_at_same_applied() {
    let applied = log_id(2, 1, 3);
    let snaps = vec![
        SnapshotBuilder::new(1).applied(applied).sm_data("k", "v1").build(),
        SnapshotBuilder::new(2).applied(applied).sm_data("k", "v2").build(),
    ];

    let violations = check(&snaps);
    assert_variant!(violations, InvariantViolation::StateMachineDivergence {
        component: "key-value data",
        ..
    });
}

#[test]
fn state_machine_safety_compares_stored_membership() {
    let applied = log_id(2, 1, 3);
    let membership_log_id = log_id(2, 1, 2);
    let config = crate::typ::majority_membership(vec![BTreeSet::from([1, 2])], vec![]);
    let mut snaps = [1, 2].map(|node| {
        let (id, mut snapshot) =
            SnapshotBuilder::new(node).committed(applied).applied(applied).sm_data("k", "v").build();
        snapshot.sm.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(membership_log_id, config.clone()));
        (id, snapshot)
    });

    tracing::info!(%applied, "Accept identical data and stored membership");
    {
        assert_no_violations!(check(&snaps));
    }

    tracing::info!(node = 2, %applied, "Reject a different membership config at the same membership log ID");
    {
        let different = crate::typ::majority_membership(vec![BTreeSet::from([1])], vec![2]);
        snaps[1].1.sm.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(membership_log_id, different));
        let violations = check(&snaps);
        let [violation @ InvariantViolation::StateMachineDivergence { index: 3, .. }] = violations.as_slice() else {
            panic!("expected only a stored membership divergence: {violations:?}");
        };
        assert_eq!(
            violation.to_string(),
            "StateMachineSafety: divergent stored membership at applied index 3 across [1, 2]"
        );
    }

    tracing::info!(node = 2, %applied, "Reject the same membership config at a different membership log ID");
    {
        snaps[1].1.sm.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(log_id(1, 1, 1), config));
        let violations = check(&snaps);
        assert_variant!(violations, InvariantViolation::StateMachineDivergence {
            index: 3,
            component: "stored membership",
            ..
        });
    }

    tracing::info!(node = 2, %applied, "Report both components when the data also differs");
    {
        snaps[1].1.sm.data.clear();
        let violations = check(&snaps);
        assert_variant!(violations, InvariantViolation::StateMachineDivergence {
            index: 3,
            component: "key-value data and stored membership",
            ..
        });
    }
}

#[test]
fn state_machine_safety_different_applied_index_not_flagged() {
    // Different last_applied → incomparable by our rule; must not flag.
    let snaps = vec![
        SnapshotBuilder::new(1).applied(log_id(1, 1, 1)).sm_data("k", "v1").build(),
        SnapshotBuilder::new(2).applied(log_id(1, 1, 2)).sm_data("k", "v2").build(),
    ];

    let violations = check(&snaps);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::StateMachineDivergence { .. })),
        "different applied indexes must not trigger StateMachineDivergence: {violations:?}"
    );
}

#[test]
fn committed_on_quorum_violation() {
    // Leader n1 reports committed(1,1,2). Among voters {1,2,3}, only n1 has it.
    // 1 of 3 is not a quorum → violation.
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(1)
            .leader(1, 1, true)
            .state(openraft::ServerState::Leader)
            .log_entries([log_id(1, 1, 1), log_id(1, 1, 2)])
            .committed(log_id(1, 1, 2))
            .membership_voters(vec![vec![1, 2, 3]])
            .build(),
        SnapshotBuilder::new(2).build(),
        SnapshotBuilder::new(3).build(),
    ];

    let violations = check(&snaps);
    assert_variant!(violations, InvariantViolation::CommittedNotOnQuorum { .. });
}

#[test]
fn committed_on_quorum_exact_majority_ok() {
    // 2 of 3 voters have the entry → legitimate majority.
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(1)
            .leader(1, 1, true)
            .state(openraft::ServerState::Leader)
            .log_entries([log_id(1, 1, 1), log_id(1, 1, 2)])
            .committed(log_id(1, 1, 2))
            .membership_voters(vec![vec![1, 2, 3]])
            .build(),
        SnapshotBuilder::new(2).log_entries([log_id(1, 1, 1), log_id(1, 1, 2)]).build(),
        SnapshotBuilder::new(3).build(),
    ];

    let violations = check(&snaps);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::CommittedNotOnQuorum { .. })),
        "2-of-3 is a majority and must not be flagged: {violations:?}"
    );
}

#[test]
fn committed_on_quorum_matches_applied_id_at_commit_index() {
    let committed = log_id(2, 1, 2);
    let mut snaps = vec![
        SnapshotBuilder::new(1)
            .term(2)
            .leader(2, 1, true)
            .state(openraft::ServerState::Leader)
            .log_entries([committed])
            .committed(committed)
            .membership_voters(vec![vec![1, 2, 3]])
            .build(),
        SnapshotBuilder::new(2).build(),
        SnapshotBuilder::new(3).build(),
    ];

    tracing::info!(%committed, "A voter without a durable log cannot witness a different ID at the commit index");
    {
        for applied in [log_id(1, 1, 2), log_id(2, 2, 2)] {
            snaps[1] = SnapshotBuilder::new(2).committed(applied).applied(applied).build();
            let violations = check(&snaps);
            assert_variant!(violations, InvariantViolation::CommittedNotOnQuorum {
                leader: 1,
                index: 2,
                ..
            });
        }
    }

    tracing::info!(%committed, "An exact applied ID supplies the second quorum witness");
    {
        snaps[1] = SnapshotBuilder::new(2).committed(committed).applied(committed).build();
        let violations = check(&snaps);
        assert!(
            !violations.iter().any(|v| matches!(v, InvariantViolation::CommittedNotOnQuorum { .. })),
            "matching applied ID must count toward CommittedOnQuorum: {violations:?}"
        );
    }
}

#[test]
fn committed_on_quorum_counts_snapshot_applied_prefix() {
    let compacted = log_id(3, 2, 10);
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(2)
            .leader(2, 1, true)
            .state(openraft::ServerState::Leader)
            .log_entries([log_id(1, 1, 1), log_id(2, 1, 2)])
            .committed(log_id(2, 1, 2))
            .membership_voters(vec![vec![1, 2, 3]])
            .build(),
        SnapshotBuilder::new(2)
            .term(3)
            .snapshot(compacted)
            .purged(compacted)
            .committed(compacted)
            .applied(compacted)
            .build(),
        SnapshotBuilder::new(3).build(),
    ];

    let violations = check(&snaps);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::CommittedNotOnQuorum { .. })),
        "snapshot-applied voter must count toward CommittedOnQuorum: {violations:?}"
    );
}

#[test]
fn committed_on_quorum_uses_old_config_before_joint_membership_log() {
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(1)
            .leader(1, 1, true)
            .state(openraft::ServerState::Leader)
            .log_entries([log_id(1, 1, 1), log_id(1, 1, 2), log_id(1, 1, 3)])
            .committed(log_id(1, 1, 2))
            .membership_voters(vec![vec![1, 2, 3], vec![1, 2, 3, 4]])
            .membership_log_id(log_id(1, 1, 3))
            .build(),
        SnapshotBuilder::new(2).log_entries([log_id(1, 1, 1), log_id(1, 1, 2)]).build(),
        SnapshotBuilder::new(3).build(),
        SnapshotBuilder::new(4).build(),
    ];

    let violations = check(&snaps);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::CommittedNotOnQuorum { .. })),
        "pre-membership entry must be checked against the old config only: {violations:?}"
    );
}

#[test]
fn committed_on_quorum_counts_crashed_voter_durable_log() {
    let entry = log_id(1, 1, 7);
    let snaps = vec![
        SnapshotBuilder::new(1)
            .term(1)
            .leader(1, 1, true)
            .state(openraft::ServerState::Leader)
            .log_entries([entry])
            .committed(entry)
            .membership_voters(vec![vec![1, 2, 3, 4]])
            .build(),
        SnapshotBuilder::new(3).build(),
        SnapshotBuilder::new(4).log_entries([entry]).build(),
    ];
    let mut logs = durable_logs(&snaps);
    logs.insert(2, LogIdListOf::<TypeConfig>::new(None, [entry]));

    let violations = check_with_durable_logs(&snaps, &logs);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::CommittedNotOnQuorum { .. })),
        "durable log on crashed voter must count toward quorum: {violations:?}"
    );
}

#[tokio::test]
async fn committed_on_quorum_excludes_unflushed_entries() {
    let log_id = log_id(1, 1, 1);
    let leader = SnapshotBuilder::new(1).term(1);
    let leader = leader.leader(1, 1, true);
    let leader = leader.state(openraft::ServerState::Leader);
    let leader = leader.log_entries([log_id]);
    let leader = leader.committed(log_id);
    let leader = leader.membership_voters(vec![vec![1, 2, 3]]);
    let snapshots = vec![leader.build()];
    let model = StorageModel {
        async_flush: true,
        flush_delay_ms: (10, 10),
        ..StorageModel::baseline()
    };
    let mut cluster = ClusterState::new();
    let mut callbacks = Vec::new();

    for node_id in [1, 2] {
        let mut store = Arc::new(LogStore::new(model.clone(), node_id));
        let entry = Entry {
            log_id,
            timestamp: Default::default(),
            payload: EntryPayload::Blank,
        };
        let (tx, rx) = TypeConfig::oneshot();
        let callback = IOFlushed::signal(tx);
        let appended = store.append([entry], callback).await;
        appended.unwrap();
        cluster.log_stores.insert(node_id, store);
        callbacks.push(rx);
    }

    let logs = cluster.get_all_durable_log_ids();
    let violations = check_with_durable_logs(&snapshots, &logs);
    match violations.as_slice() {
        [
            InvariantViolation::CommittedNotOnQuorum {
                leader: 1,
                index: 1,
                voters,
                write_size: 2,
                matching,
            },
        ] => {
            assert_eq!(voters, &[1, 2, 3]);
            let expected_matching = Vec::<NodeId>::new();
            assert_eq!(matching, &expected_matching);
        }
        _ => panic!("expected an unflushed quorum violation: {violations:?}"),
    }

    for callback in callbacks {
        let flushed = callback.await.unwrap();
        flushed.unwrap();
    }
    let logs = cluster.get_all_durable_log_ids();
    let violations = check_with_durable_logs(&snapshots, &logs);
    let no_violations = violations.is_empty();
    assert!(no_violations, "flushed quorum rejected: {violations:?}");
}

#[cfg(feature = "threshold-membership")]
#[test]
fn committed_on_quorum_counts_write_size() {
    // 5 voters with read_size 4 and write_size 2: an entry commits once 2 voters store it.
    let leader = || {
        let nodes: std::collections::BTreeMap<NodeId, crate::typ::Node> =
            (1..=5).map(|id| (id, crate::typ::Node::default())).collect();
        let voters = nodes.keys().copied().collect();
        let membership = crate::typ::Membership::new(voters, 2, nodes).unwrap();

        let (id, mut snapshot) = SnapshotBuilder::new(1)
            .term(1)
            .leader(1, 1, true)
            .state(openraft::ServerState::Leader)
            .log_entries([log_id(1, 1, 1), log_id(1, 1, 2)])
            .committed(log_id(1, 1, 2))
            .build();
        snapshot.raft.membership.last = Some(Arc::new(AtLogPositionOf::<TypeConfig, _>::new(
            log_id(1, 1, 1),
            membership,
        )));
        (id, snapshot)
    };

    let stored_by_two = vec![
        leader(),
        SnapshotBuilder::new(2).log_entries([log_id(1, 1, 1), log_id(1, 1, 2)]).build(),
    ];
    let violations = check(&stored_by_two);
    assert!(
        !violations.iter().any(|v| matches!(v, InvariantViolation::CommittedNotOnQuorum { .. })),
        "2 of 5 voters reach write size 2: {violations:?}"
    );

    let stored_by_leader = vec![leader(), SnapshotBuilder::new(2).build()];
    let violations = check(&stored_by_leader);
    let mut got = Vec::new();
    for violation in &violations {
        if matches!(violation, InvariantViolation::CommittedNotOnQuorum { .. }) {
            got.push(violation.to_string());
        }
    }
    let want = "CommittedOnQuorum: leader n1 committed index 2; only [1] of voters [1, 2, 3, 4, 5] \
                have matching entry, fewer than write size 2";
    assert_eq!(vec![want.to_string()], got);
}

#[test]
fn state_ordering_applied_beyond_committed() {
    let snaps = vec![
        SnapshotBuilder::new(1)
            .log_entries([log_id(1, 1, 1), log_id(1, 1, 2), log_id(1, 1, 3)])
            .committed(log_id(1, 1, 1))
            .applied(log_id(1, 1, 3))
            .build(),
    ];

    let violations = check(&snaps);
    assert_variant!(violations, InvariantViolation::StateOrdering {
        lower: "applied",
        higher: "committed",
        ..
    });
}

#[test]
fn committed_immutable_catches_cross_tick_leader_id_change() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).term(1).log_entries([log_id(1, 1, 1)]).committed(log_id(1, 1, 1)).build()];
    let r1 = checker.check(&tick1);
    assert_no_violations!(r1.violations);

    // Same index 1, but now with a different leader id. This is only
    // detectable as a cross-tick violation.
    let tick2 = vec![SnapshotBuilder::new(2).term(2).log_entries([log_id(2, 2, 1)]).committed(log_id(2, 2, 1)).build()];
    let r2 = checker.check(&tick2);
    assert_variant!(r2.violations, InvariantViolation::CommittedChanged { index: 1, .. });
}

#[test]
fn committed_immutable_ignores_unwitnessed_snapshot_prefix() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).term(1).log_entries([log_id(1, 1, 5)]).committed(log_id(1, 1, 5)).build()];
    let r1 = checker.check(&tick1);
    assert_no_violations!(r1.violations);

    let compacted = log_id(2, 2, 10);
    let tick2 = vec![
        SnapshotBuilder::new(1)
            .term(2)
            .snapshot(compacted)
            .purged(compacted)
            .committed(compacted)
            .applied(compacted)
            .build(),
    ];

    let r2 = checker.check(&tick2);
    assert_no_violations!(r2.violations);
}

#[test]
fn monotonic_term_regression() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).term(5).build()];
    assert_no_violations!(checker.check(&tick1).violations);

    let tick2 = vec![SnapshotBuilder::new(1).term(3).build()];
    let r = checker.check(&tick2);
    assert_variant!(r.violations, InvariantViolation::TermRegressed {
        previous: 5,
        current: 3,
        ..
    });
}

#[test]
fn monotonic_commit_index_regression() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![
        SnapshotBuilder::new(1)
            .log_entries([log_id(1, 1, 1), log_id(1, 1, 5)])
            .committed(log_id(1, 1, 5))
            .build(),
    ];
    assert_no_violations!(checker.check(&tick1).violations);

    let tick2 = vec![
        SnapshotBuilder::new(1)
            .log_entries([log_id(1, 1, 1), log_id(1, 1, 3)])
            .committed(log_id(1, 1, 3))
            .build(),
    ];
    let r = checker.check(&tick2);
    assert_variant!(r.violations, InvariantViolation::CommitIndexRegressed {
        previous: Some(5),
        current: Some(3),
        ..
    });
}

#[test]
fn monotonic_commit_index_zero_can_only_disappear_after_crash() {
    let mut checker = InvariantChecker::default();
    let entry = log_id(1, 1, 0);
    let uncommitted = [SnapshotBuilder::new(1).log_entries([entry]).build()];
    let committed = [SnapshotBuilder::new(1).log_entries([entry]).committed(entry).build()];

    tracing::info!(node = 1, index = 0, "Record the first commit as forward progress");
    {
        assert_no_violations!(checker.check(&uncommitted).violations);
        assert_no_violations!(checker.check(&committed).violations);
    }

    tracing::info!(node = 1, index = 0, "Reject the missing commit without a crash");
    {
        let violations = checker.check(&uncommitted).violations;
        let [
            violation @ InvariantViolation::CommitIndexRegressed {
                node: 1,
                previous: Some(0),
                current: None,
            },
        ] = violations.as_slice()
        else {
            panic!("expected only a lost commit: {violations:?}");
        };
        assert_eq!(
            violation.to_string(),
            "MonotonicCommitIndex: n1 committed Some(0) -> None"
        );
    }

    tracing::info!(
        node = 1,
        index = 0,
        "Allow a recorded crash to clear the commit baseline"
    );
    {
        assert_no_violations!(checker.check(&committed).violations);
        checker.on_node_crash(1);
        assert_no_violations!(checker.check(&uncommitted).violations);
    }
}

#[tokio::test]
async fn commit_index_can_recover_from_its_durable_prefix() {
    tracing::info!("Persist node 1's log and commit through index 3");
    let mut store = {
        let model = StorageModel {
            async_flush: true,
            flush_delay_ms: (10, 10),
            ..StorageModel::baseline()
        };
        let mut store = Arc::new(LogStore::new(model, 0));
        let vote = Vote::new_committed(1, 1);
        let saved = store.save_vote(&vote).await;
        saved.unwrap();
        let entries: Vec<_> = (1..=3)
            .map(|index| Entry {
                log_id: log_id(1, 1, index),
                timestamp: Default::default(),
                payload: EntryPayload::Blank,
            })
            .collect();
        let (tx, rx) = TypeConfig::oneshot();
        let callback = IOFlushed::signal(tx);
        let appended = store.append(entries, callback).await;
        appended.unwrap();
        let flushed = rx.await.unwrap();
        flushed.unwrap();
        let saved = store.save_committed(Some(log_id(1, 1, 3))).await;
        saved.unwrap();
        let saved = store.save_vote(&vote).await;
        saved.unwrap();
        store
    };

    tracing::info!("Observe node 1's unflushed commit through index 5");
    let mut checker = {
        let entries: Vec<_> = (4..=5)
            .map(|index| Entry {
                log_id: log_id(1, 1, index),
                timestamp: Default::default(),
                payload: EntryPayload::Blank,
            })
            .collect();
        let appended = store.append(entries, IOFlushed::noop()).await;
        appended.unwrap();
        let saved = store.save_committed(Some(log_id(1, 1, 5))).await;
        saved.unwrap();

        let mut checker = InvariantChecker::default();
        let before = SnapshotBuilder::new(1).term(1);
        let before = before.leader(1, 1, true);
        let before = before.log_entries([log_id(1, 1, 1), log_id(1, 1, 5)]);
        let before = before.committed(log_id(1, 1, 5));
        let before = before.applied(log_id(1, 1, 3));
        let before = vec![before.build()];
        let result = checker.check(&before);
        let no_violations = result.violations.is_empty();
        assert!(no_violations, "initial snapshot rejected: {:?}", result.violations);
        checker
    };

    tracing::info!("Recover node 1 at index 3 after a power loss");
    {
        store.crash(true);
        checker.on_node_crash(1);
        let recovered = store.read_committed().await.unwrap();
        assert_eq!(recovered, Some(log_id(1, 1, 3)));
        let after = SnapshotBuilder::new(1).term(1);
        let after = after.leader(1, 1, true);
        let after = after.log_entries([log_id(1, 1, 1), log_id(1, 1, 3)]);
        let after = after.committed(recovered.unwrap());
        let after = after.applied(log_id(1, 1, 3));
        let after = vec![after.build()];
        let result = checker.check(&after);
        let no_violations = result.violations.is_empty();
        assert!(no_violations, "recovered snapshot rejected: {:?}", result.violations);
    }
}

#[test]
fn crash_resets_only_the_affected_node() {
    let mut checker = InvariantChecker::default();
    let mut before = Vec::new();
    for node_id in [1, 2] {
        let snapshot = SnapshotBuilder::new(node_id).log_entries([log_id(1, 1, 1), log_id(1, 1, 5)]);
        let snapshot = snapshot.committed(log_id(1, 1, 5));
        before.push(snapshot.build());
    }
    let result = checker.check(&before);
    let no_violations = result.violations.is_empty();
    assert!(no_violations, "initial snapshots rejected: {:?}", result.violations);

    checker.on_node_crash(1);
    let mut after = Vec::new();
    for node_id in [1, 2] {
        let snapshot = SnapshotBuilder::new(node_id).log_entries([log_id(1, 1, 1), log_id(1, 1, 3)]);
        let snapshot = snapshot.committed(log_id(1, 1, 3));
        after.push(snapshot.build());
    }
    let result = checker.check(&after);
    match result.violations.as_slice() {
        [
            InvariantViolation::CommitIndexRegressed {
                node: 2,
                previous: Some(5),
                current: Some(3),
            },
        ] => {}
        _ => panic!("expected only node 2 to regress: {:?}", result.violations),
    }
}

#[test]
fn durable_history_is_still_checked_after_crash() {
    let mut checker = InvariantChecker::default();
    let before = SnapshotBuilder::new(1).term(2);
    let before = before.leader(2, 1, true);
    let before = before.log_entries([log_id(1, 1, 1), log_id(1, 1, 5)]);
    let before = before.committed(log_id(1, 1, 5));
    let before = before.applied(log_id(1, 1, 3));
    let before = vec![before.build()];
    let result = checker.check(&before);
    let no_violations = result.violations.is_empty();
    assert!(no_violations, "initial snapshot rejected: {:?}", result.violations);

    checker.on_node_crash(1);
    let after = SnapshotBuilder::new(1).term(2);
    let after = after.leader(1, 1, true);
    let after = after.log_entries([log_id(1, 1, 1), log_id(1, 1, 3)]);
    let after = after.committed(log_id(1, 1, 3));
    let after = after.applied(log_id(1, 1, 2));
    let after = vec![after.build()];
    let result = checker.check(&after);
    match result.violations.as_slice() {
        [
            InvariantViolation::AppliedIndexRegressed {
                node: 1,
                previous: Some(3),
                current: Some(2),
            },
            InvariantViolation::VoteRegressed {
                node: 1,
                previous,
                current,
            },
        ] => {
            let previous_vote = Vote::new_committed(2, 1).to_string();
            let current_vote = Vote::new_committed(1, 1).to_string();
            assert_eq!(previous, &previous_vote);
            assert_eq!(current, &current_vote);
        }
        _ => panic!("expected durable regressions: {:?}", result.violations),
    }
}

#[test]
fn monotonic_applied_index_regression() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).applied(log_id(1, 1, 7)).build()];
    assert_no_violations!(checker.check(&tick1).violations);

    let tick2 = vec![SnapshotBuilder::new(1).applied(log_id(1, 1, 4)).build()];
    let r = checker.check(&tick2);
    assert_variant!(r.violations, InvariantViolation::AppliedIndexRegressed {
        previous: Some(7),
        current: Some(4),
        ..
    });
}

#[test]
fn monotonic_applied_index_zero_cannot_disappear_after_crash() {
    let mut checker = InvariantChecker::default();
    let entry = log_id(1, 1, 0);

    tracing::info!(node = 1, index = 0, "Record the first applied entry");
    {
        let before = [SnapshotBuilder::new(1).log_entries([entry]).committed(entry).applied(entry).build()];
        assert_no_violations!(checker.check(&before).violations);
    }

    tracing::info!(node = 1, index = 0, "Reject the loss of applied progress after a crash");
    {
        checker.on_node_crash(1);
        let after = [SnapshotBuilder::new(1).log_entries([entry]).committed(entry).build()];
        let violations = checker.check(&after).violations;
        let [
            violation @ InvariantViolation::AppliedIndexRegressed {
                node: 1,
                previous: Some(0),
                current: None,
            },
        ] = violations.as_slice()
        else {
            panic!("expected only a lost applied entry: {violations:?}");
        };
        assert_eq!(
            violation.to_string(),
            "MonotonicAppliedIndex: n1 applied Some(0) -> None"
        );
    }
}

#[test]
fn sm_key_regression_detected() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).sm_key_at("k", log_id(1, 1, 5)).build()];
    assert_no_violations!(checker.check(&tick1).violations);

    // The key rolled back to an older writing log id.
    let tick2 = vec![SnapshotBuilder::new(1).sm_key_at("k", log_id(1, 1, 3)).build()];
    let r = checker.check(&tick2);
    assert_variant!(r.violations, InvariantViolation::SmKeyRegressed {
        node: 1,
        current: Some(_),
        ..
    });
}

#[test]
fn sm_key_vanished_detected() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).sm_key_at("k", log_id(1, 1, 5)).build()];
    assert_no_violations!(checker.check(&tick1).violations);

    // Keys are never deleted: disappearing is a rollback.
    let tick2 = vec![SnapshotBuilder::new(1).build()];
    let r = checker.check(&tick2);
    assert_variant!(r.violations, InvariantViolation::SmKeyRegressed {
        node: 1,
        current: None,
        ..
    });
}

#[test]
fn sm_key_progress_is_clean() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).sm_key_at("k", log_id(1, 1, 5)).build()];
    assert_no_violations!(checker.check(&tick1).violations);

    // Same position, advanced position, new keys, and a new node: all fine.
    let tick2 = vec![
        SnapshotBuilder::new(1).sm_key_at("k", log_id(2, 2, 8)).sm_key_at("k2", log_id(2, 2, 9)).build(),
        SnapshotBuilder::new(2).sm_key_at("k", log_id(1, 1, 5)).build(),
    ];
    assert_no_violations!(checker.check(&tick2).violations);
}

#[test]
fn sm_key_checked_across_node_downtime() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).sm_key_at("k", log_id(1, 1, 5)).build()];
    assert_no_violations!(checker.check(&tick1).violations);

    // Node 1 is down: it drops out of the snapshot list entirely.
    assert_no_violations!(checker.check(&[]).violations);

    // Storage is durable, so it must come back at-or-ahead of where it was.
    let tick3 = vec![SnapshotBuilder::new(1).sm_key_at("k", log_id(1, 1, 3)).build()];
    let r = checker.check(&tick3);
    assert_variant!(r.violations, InvariantViolation::SmKeyRegressed { node: 1, .. });
}

#[test]
fn monotonic_vote_regression() {
    let mut checker = InvariantChecker::default();

    let tick1 = vec![SnapshotBuilder::new(1).term(5).leader(5, 2, true).build()];
    assert_no_violations!(checker.check(&tick1).violations);

    // Regress the vote: drop the committed flag at the same (term, leader_id).
    let tick2 = vec![SnapshotBuilder::new(1).term(5).leader(5, 2, false).build()];
    let r = checker.check(&tick2);
    assert_variant!(r.violations, InvariantViolation::VoteRegressed { .. });
}
