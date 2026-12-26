//! Leader Completeness (Paper §3.6.3, Vanlightly `LeaderHasAllAckedValues`).
//!
//! > If a log entry is committed in a given term, then that entry will be
//! > present in the logs of the leaders for all higher-numbered terms.
//!
//! # Operational interpretation
//!
//! A confirmed leader has a flushed, quorum-granted vote for itself. It must
//! contain entries committed by lower `CLeaderId`s, even in the same term.
//!
//! An entry's author need not have committed it. Without relaxed reads, as in
//! this simulation, `cluster_committed` names an entry committed by its own
//! leader. That leader also committed its prefix, unless it was committed
//! earlier. `local_committed` can stop inside that prefix and does not identify
//! the leader that committed it.

use std::collections::BTreeMap;

use openraft::vote::RaftLeaderId;

use super::CLeaderId;
use super::violation::InvariantViolation;
use crate::cluster::FullNodeSnapshot;
use crate::typ::LogId;
use crate::typ::NodeId;

#[derive(Default)]
pub(super) struct Witness {
    /// Earliest observed commit bound for each entry, including purged entries.
    committed_by: BTreeMap<LogId, CLeaderId>,
}

impl Witness {
    pub(super) fn check_and_record(
        &mut self,
        snapshots: &[(NodeId, FullNodeSnapshot)],
        violations: &mut Vec<InvariantViolation>,
    ) {
        for (_, s) in snapshots {
            let Some(frontier) = s.raft.cluster_committed else {
                continue;
            };
            let committed_by = *frontier.committed_leader_id();
            self.record(frontier, committed_by);

            // A report can arrive before the matching log. Only a log with
            // the reported endpoint identifies the prefix it committed.
            let logs = &s.raft.log_id_list;
            if logs.get(frontier.index()) != Some(frontier) {
                continue;
            }
            let first = logs.purged().map(|id| id.index()).unwrap_or(0);
            for idx in first..frontier.index() {
                if let Some(entry) = logs.get(idx) {
                    self.record(entry, committed_by);
                }
            }
        }

        for (node_id, s) in snapshots {
            let vote = &s.raft.vote;
            if !vote.is_committed() || vote.leader_id().node_id() != node_id {
                continue;
            }
            let leader_clid = vote.leader_id().to_committed();
            let logs = &s.raft.log_id_list;
            let purged_idx = logs.purged().map(|id| id.index());

            for (entry, committed_by) in &self.committed_by {
                if *committed_by >= leader_clid {
                    continue;
                }
                let idx = entry.index();
                let has_it = match logs.get(idx) {
                    Some(lid) => lid == *entry,
                    // The snapshot covers the prefix below the purged entry.
                    None => purged_idx.is_some_and(|purged| idx < purged),
                };
                if !has_it {
                    violations.push(InvariantViolation::LeaderMissingCommitted {
                        leader: *node_id,
                        leader_id: leader_clid,
                        missing_index: idx,
                        committed_by: *committed_by,
                    });
                }
            }
        }
    }

    fn record(&mut self, entry: LogId, committed_by: CLeaderId) {
        let earliest = self.committed_by.entry(entry).or_insert(committed_by);
        *earliest = (*earliest).min(committed_by);
    }
}
