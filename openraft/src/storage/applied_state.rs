use openraft_macros::since;

use crate::RaftTypeConfig;
use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::MembershipOf;

/// The state machine's last applied log position and stored membership.
#[since(version = "0.10.3")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppliedState<C>
where C: RaftTypeConfig
{
    /// The last applied log position and the greatest timestamp in the applied prefix.
    pub last_applied: Option<AtLogPositionOf<C, ()>>,

    /// The last stored membership with its own log ID and timestamp.
    ///
    /// Its position may be ahead of `last_applied` if the logs needed for recovery are retained.
    pub last_membership: Option<AtLogPositionOf<C, MembershipOf<C>>>,
}
