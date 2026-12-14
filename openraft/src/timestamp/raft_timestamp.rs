use std::fmt::Debug;
use std::fmt::Display;

use openraft_macros::since;

use crate::base::OptionalFeatures;

/// A timestamp that a log entry can carry: the type of [`RaftTypeConfig::Timestamp`] and of
/// [`Timestamped::Timestamp`].
///
/// Every replica reads the same timestamp from the same entry, so a state machine can use it as a
/// time that all replicas agree on, where its own clock in `apply()` would differ between them.
/// `PartialOrd` lets a reader keep the greatest timestamp it has seen.
///
/// The trait is implemented for every type that satisfies its supertraits, such as `u64`
/// milliseconds since the Unix epoch.
///
/// [`RaftTypeConfig::Timestamp`]: crate::RaftTypeConfig::Timestamp
/// [`Timestamped::Timestamp`]: crate::timestamp::Timestamped::Timestamp
#[since(version = "0.10.3")]
pub trait RaftTimestamp
where Self: OptionalFeatures + Debug + Display + Clone + PartialOrd + 'static
{
}

impl<T> RaftTimestamp for T where T: OptionalFeatures + Debug + Display + Clone + PartialOrd + 'static {}
