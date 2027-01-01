use std::collections::BTreeSet;

use openraft::RaftTypeConfig;
use openraft::alias::LogIdOf;
use openraft::macros::since;
use openraft::metrics::MembershipMetrics;
use serde::Deserialize;
use serde::Serialize;

/// The result of one promotion attempt. The membership is the contacted node's last observation,
/// which may lag the outcome or the current leader.
#[since(version = "0.10.3")]
#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct PromotionReport<C>
where C: RaftTypeConfig
{
    pub outcome: PromotionOutcome<C>,
    pub leader: Option<C::NodeId>,
    pub membership: MembershipMetrics<C>,
    /// Nodes that passed the replication wait during this attempt, not a current guarantee.
    pub caught_up: BTreeSet<C::NodeId>,
}

/// Where an incomplete promotion stopped.
#[since(version = "0.10.3")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromotionStage {
    Observe,
    LearnerSetup,
    CatchUp,
    Joint,
    Promote,
}

/// A rejection describes the failing proposal only: earlier learner or joint entries may already
/// be committed. Neither a rejection nor an unknown result rolls back those entries.
#[since(version = "0.10.3")]
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", bound = "")]
pub enum PromotionOutcome<C>
where C: RaftTypeConfig
{
    /// One learner was added. Re-read before attempting any further change.
    LearnerAdded { node_id: C::NodeId, log_id: LogIdOf<C> },
    /// The intended learners are voters in an observed or acknowledged committed uniform config.
    Committed {
        log_id: LogIdOf<C>,
        voters: BTreeSet<C::NodeId>,
    },
    /// No proposal was made at this stage. Re-read the leader and membership before retrying.
    Pending { stage: PromotionStage, reason: String },
    /// The observation or proposal was refused. Some reasons require operator action.
    Rejected {
        stage: PromotionStage,
        retryable: bool,
        reason: String,
    },
    /// A proposal may have taken effect. Reconcile against the current leader before retrying.
    Unknown { stage: PromotionStage, reason: String },
}
