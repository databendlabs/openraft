use openraft_macros::since;

use crate::impls::Entry;
use crate::impls::NoTimestamp;

/// A value paired with a Raft log ID and timestamp.
///
/// This alias for [`Entry`] describes state associated with a log position. The caller's
/// contract defines the timestamp: for example, [`AppliedState`](crate::storage::AppliedState)
/// pairs the last applied log ID with the greatest timestamp of the applied prefix.
#[since(version = "0.10.3")]
pub type AtLogPosition<CLID, P, T = NoTimestamp> = Entry<CLID, P, T>;
