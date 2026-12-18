use std::time::Duration;

use openraft::timestamp::RaftTimestamp;
use openraft_macros::since;

/// A timestamp that counts a unit of time from an origin, so that a duration can be added to it.
///
/// [`RaftTimestamp`] only orders timestamps. The helpers of this crate also measure time: a
/// session expires a TTL after its last request, and a deadline is a timestamp plus a delay.
///
/// `Default` is the origin, which stands for no timestamp, so it must not be greater than any
/// other value, as [`RaftTimestamp`] requires. `Ord` gives all timestamps one order, so that a
/// table can sort by them. [`Nanos`] implements the trait.
///
/// [`Nanos`]: crate::Nanos
#[since(version = "0.10.3")]
pub trait LogTime
where Self: RaftTimestamp + Ord + Copy
{
    /// The smallest step between two timestamps, such as one nanosecond for [`Nanos`].
    ///
    /// Use it where a value one step greater is needed, such as in [`TimestampSource::next()`],
    /// which must return more than its argument.
    ///
    /// [`Nanos`]: crate::Nanos
    /// [`TimestampSource::next()`]: openraft::timestamp::TimestampSource::next
    #[since(version = "0.10.3")]
    const UNIT: Duration;

    /// Return the time `d` after `self`, or the greatest timestamp if that does not fit.
    #[since(version = "0.10.3")]
    fn saturating_add(self, d: Duration) -> Self;

    /// Return the time from `earlier` to `self`, or zero if `earlier` is not before `self`.
    #[since(version = "0.10.3")]
    fn saturating_duration_since(self, earlier: Self) -> Duration;
}
