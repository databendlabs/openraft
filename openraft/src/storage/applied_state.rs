use openraft_macros::since;

use crate::type_config::alias::EntryOf;
use crate::type_config::alias::MembershipOf;

/// The state machine's last applied log and membership, each absent until applied.
///
/// The first entry has a unit payload and carries the greatest timestamp of the applied prefix.
/// The second entry carries the last membership and that entry's own timestamp.
#[since(version = "0.10.3")]
pub type AppliedState<C> = (Option<EntryOf<C, ()>>, Option<EntryOf<C, MembershipOf<C>>>);
