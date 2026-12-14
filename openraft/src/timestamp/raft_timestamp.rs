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
/// `Default` is the timestamp of none: an entry that stores no timestamp returns it, and a node
/// that knows of none passes it to [`TimestampSource::now()`]. It must not be greater than a
/// timestamp that a source returns, as `0` is not for `u64` milliseconds, so that keeping the
/// greatest timestamp never keeps it in place of a real one.
///
/// `Eq` makes equality reflexive, so a reader can tell the default from a real timestamp, and a
/// type that holds a timestamp can derive `Eq`. A float is therefore no timestamp, because its
/// `NaN` does not equal itself:
///
/// ```compile_fail,E0277
/// use openraft::timestamp::RaftTimestamp;
///
/// fn timestamp<T>(_: T)
/// where T: RaftTimestamp {
/// }
///
/// timestamp(1.5_f64);
/// ```
///
/// The trait is implemented for every type that satisfies its supertraits, such as `u64`
/// milliseconds since the Unix epoch.
///
/// [`RaftTypeConfig::Timestamp`]: crate::RaftTypeConfig::Timestamp
/// [`Timestamped::Timestamp`]: crate::timestamp::Timestamped::Timestamp
/// [`TimestampSource::now()`]: crate::timestamp::TimestampSource::now
#[since(version = "0.10.3")]
pub trait RaftTimestamp
where Self: OptionalFeatures + Debug + Display + Clone + PartialOrd + Eq + Default + 'static
{
}

impl<T> RaftTimestamp for T where T: OptionalFeatures + Debug + Display + Clone + PartialOrd + Eq + Default + 'static {}
