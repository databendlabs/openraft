use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::time::Duration;

use openraft::Membership;
use openraft::Precondition;
use openraft::Raft;
use openraft::RaftTypeConfig;
use openraft::ReadPolicy;
use openraft::ServerState;
use openraft::alias::NodeIdOf;
use openraft::alias::NodeOf;
use openraft::async_runtime::Instant;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::ChangeMembershipError;
use openraft::errors::ClientWriteError;
use openraft::errors::RaftError;
use openraft::errors::VoterPromotionError;
use openraft::impls::ChangeMembers;
use openraft::macros::since;
use openraft::raft::ClientWriteResponse;
use openraft::storage::RaftStateMachine;
use openraft::type_config::TypeConfigExt;
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftVote;

use crate::PromotionOutcome;
use crate::PromotionReport;
use crate::PromotionStage;

/// Take one bounded step toward promoting the given nodes in a majority-quorum cluster.
///
/// Call the current leader. The caller discovers it again before retrying and passes the same
/// intended node IDs, not a replacement voter set. A `Some(node)` value authorizes adding that ID
/// if missing. Use `None` for an existing node or once its addition has been confirmed. Never
/// authorize adding a missing node that another operator may have intentionally removed.
///
/// An attempt may commit one learner addition, or wait for replication and propose a voter edit.
/// The voter edit preserves the latest voters and learners; it may finish a joint config only if
/// its final set is exactly the first set plus the requested IDs. A different joint config is left
/// for its owner to resolve. No step treats a joint config as a successful promotion.
#[since(version = "0.10.3")]
pub async fn promote_learners<C, SM>(
    raft: &Raft<C, SM>,
    learners: &BTreeMap<C::NodeId, Option<C::Node>>,
    timeout: Duration,
) -> PromotionReport<C>
where
    C: RaftTypeConfig<
            Membership = Membership<NodeIdOf<C>, NodeOf<C>>,
            MembershipEdit = ChangeMembers<NodeIdOf<C>, NodeOf<C>>,
        >,
    SM: RaftStateMachine<C>,
{
    let mut caught_up = BTreeSet::new();
    let outcome = attempt(raft, learners, timeout, &mut caught_up).await;
    let metrics = raft.metrics().borrow_watched().clone();
    PromotionReport {
        outcome,
        leader: metrics.current_leader,
        membership: metrics.membership,
        caught_up,
    }
}

async fn attempt<C, SM>(
    raft: &Raft<C, SM>,
    learners: &BTreeMap<C::NodeId, Option<C::Node>>,
    timeout: Duration,
    caught_up: &mut BTreeSet<C::NodeId>,
) -> PromotionOutcome<C>
where
    C: RaftTypeConfig<
            Membership = Membership<NodeIdOf<C>, NodeOf<C>>,
            MembershipEdit = ChangeMembers<NodeIdOf<C>, NodeOf<C>>,
        >,
    SM: RaftStateMachine<C>,
{
    if learners.is_empty() {
        return rejected(PromotionStage::LearnerSetup, false, "no learners requested");
    }
    let Some(deadline) = C::now().checked_add(timeout) else {
        return rejected(PromotionStage::Observe, false, "attempt timeout is out of range");
    };
    let read = match C::timeout_at(deadline, raft.ensure_linearizable(ReadPolicy::ReadIndex)).await {
        Ok(Ok(read)) => read,
        Ok(Err(e)) => return rejected(PromotionStage::Observe, true, e.to_string()),
        Err(_) => return pending(PromotionStage::Observe, "timed out confirming leadership"),
    };

    let metrics = raft.metrics().borrow_watched().clone();
    if metrics.state != ServerState::Leader
        || !metrics.vote.is_committed()
        || &metrics.vote.leader_id().to_committed() != read.committed_leader_id()
        || metrics.last_applied.as_ref() < Some(read.log_id())
    {
        return pending(PromotionStage::Observe, "leader changed or metrics have not caught up");
    }
    let Some(last) = &metrics.membership.last else {
        return pending(PromotionStage::Observe, "no membership observed");
    };
    if metrics.membership.committed_log_id() != Some(&last.log_id) {
        return pending(PromotionStage::Observe, "effective membership is not yet committed");
    }

    let membership = &last.payload;
    let configs = membership.get_joint_config();
    let Some(before) = configs.first() else {
        return pending(PromotionStage::Observe, "no voter configuration observed");
    };
    let voters = before.iter().chain(learners.keys()).cloned().collect::<BTreeSet<_>>();
    match configs.as_slice() {
        [_] => {}
        [_, target] if target == &voters => {}
        _ => return pending(PromotionStage::Joint, "another joint membership must finish first"),
    }

    let mut missing = None;
    for (id, node) in learners {
        match (membership.get_node(id), node) {
            (Some(current), Some(node)) if current != node => {
                return rejected(
                    PromotionStage::LearnerSetup,
                    false,
                    format!("node {id} has different metadata"),
                );
            }
            (None, None) => {
                return rejected(PromotionStage::LearnerSetup, false, format!("learner {id} is absent"));
            }
            (None, Some(node)) => {
                missing.get_or_insert((id, node));
            }
            (Some(_), _) => {}
        }
    }
    if let Some((id, node)) = missing {
        if C::now() >= deadline {
            return pending(PromotionStage::LearnerSetup, "no time left to propose learner addition");
        }
        let result = C::timeout_at(deadline, raft.add_learner(id.clone(), node.clone(), false)).await;
        return match result {
            Ok(Ok(resp)) if resp.membership.as_ref().and_then(|m| m.get_node(id)) == Some(node) => {
                PromotionOutcome::LearnerAdded {
                    node_id: id.clone(),
                    log_id: resp.log_id,
                }
            }
            Ok(Ok(_)) => rejected(
                PromotionStage::LearnerSetup,
                false,
                format!("node {id} has different metadata"),
            ),
            Ok(Err(e)) => write_failure(PromotionStage::LearnerSetup, e),
            Err(_) => unknown(PromotionStage::LearnerSetup, "timed out waiting for learner addition"),
        };
    }
    if configs.len() == 1 && before == &voters {
        return PromotionOutcome::Committed {
            log_id: last.log_id.clone(),
            voters,
        };
    }

    for id in voters.difference(before) {
        let time_left = deadline.saturating_duration_since(C::now());
        let result = raft
            .wait(Some(time_left))
            .replication(
                id.clone(),
                Some(last.log_id.index()),
                raft.config().replication_lag_threshold,
            )
            .await;
        let observation = match result {
            Ok(metrics) => metrics,
            Err(e) => return pending(PromotionStage::CatchUp, e.to_string()),
        };
        if observation.vote != metrics.vote || observation.membership.last_log_id() != Some(&last.log_id) {
            return pending(PromotionStage::CatchUp, "leader or membership changed during catch-up");
        }
        caught_up.insert(id.clone());
    }

    if C::now() >= deadline {
        return pending(PromotionStage::CatchUp, "catch-up used the attempt deadline");
    }
    let guard = [
        Precondition::LastMembershipLogId {
            last_membership_log_id: Some(last.log_id.clone()),
        },
        Precondition::CommittedLeaderId {
            committed_leader_id: read.committed_leader_id().clone(),
        },
    ];
    let edit = ChangeMembers::ReplaceAllVoters(voters.clone());
    match C::timeout_at(deadline, raft.change_membership_if(edit, true, guard)).await {
        Ok(Ok(ClientWriteResponse { log_id, .. })) => PromotionOutcome::Committed { log_id, voters },
        Ok(Err(e)) => write_failure(PromotionStage::Promote, e),
        Err(_) => unknown(PromotionStage::Promote, "timed out waiting for promotion"),
    }
}

fn pending<C>(stage: PromotionStage, reason: impl Into<String>) -> PromotionOutcome<C>
where C: RaftTypeConfig {
    PromotionOutcome::Pending {
        stage,
        reason: reason.into(),
    }
}

fn rejected<C>(stage: PromotionStage, retryable: bool, reason: impl Into<String>) -> PromotionOutcome<C>
where C: RaftTypeConfig {
    PromotionOutcome::Rejected {
        stage,
        retryable,
        reason: reason.into(),
    }
}

fn unknown<C>(stage: PromotionStage, reason: impl Into<String>) -> PromotionOutcome<C>
where C: RaftTypeConfig {
    PromotionOutcome::Unknown {
        stage,
        reason: reason.into(),
    }
}

fn write_failure<C>(stage: PromotionStage, err: RaftError<C, ClientWriteError<C>>) -> PromotionOutcome<C>
where C: RaftTypeConfig {
    let reason = err.to_string();
    match err {
        RaftError::Fatal(_) | RaftError::APIError(ClientWriteError::LogEntryDiscarded(_)) => unknown(stage, reason),
        RaftError::APIError(e) => rejected(
            stage,
            matches!(
                e,
                ClientWriteError::ForwardToLeader(_)
                    | ClientWriteError::PreconditionFailed(_)
                    | ClientWriteError::ChangeMembershipError(
                        ChangeMembershipError::InProgress(_)
                            | ChangeMembershipError::UncommittedLeaderLog(_)
                            | ChangeMembershipError::VoterPromotion(
                                VoterPromotionError::NotReachable { .. } | VoterPromotionError::NotCaughtUp { .. }
                            )
                    )
            ),
            reason,
        ),
    }
}

#[cfg(test)]
mod promote_learners_test;
