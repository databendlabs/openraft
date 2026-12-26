use openraft_macros::since;

use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::MembershipOf;

/// The state machine's last applied log position and stored membership.
///
/// The first value pairs the last applied log ID with the greatest timestamp of the applied
/// prefix. The second pairs the last stored membership with its own log ID and timestamp.
#[since(version = "0.10.3")]
pub type AppliedState<C> = (
    Option<AtLogPositionOf<C, ()>>,
    Option<AtLogPositionOf<C, MembershipOf<C>>>,
);
