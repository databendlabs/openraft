use openraft_macros::since;

use crate::OptionalSend;
use crate::timestamp::RaftTimestamp;

/// Produces the timestamps that one Raft node stores in the entries it appends as leader.
///
/// Install a source with [`UnstartedRaft::with_timestamp_source()`]. The leader calls
/// [`now()`](Self::now) for each entry it appends, with the timestamp before it. The source
/// decides whether timestamps may repeat or must increase: returning `last` keeps them
/// non-decreasing, and returning more than `last` makes each one unique.
///
/// Each node needs its own instance, so that nodes in one process can run their own clocks.
/// `&mut self` lets a source keep state between calls.
///
/// # Examples
///
/// A wall clock in milliseconds since the Unix epoch, which never returns less than `last`:
///
/// ```
/// use std::time::SystemTime;
/// use std::time::UNIX_EPOCH;
///
/// use openraft::timestamp::TimestampSource;
///
/// struct WallClockMs;
///
/// impl TimestampSource<u64> for WallClockMs {
///     fn now(&mut self, last: Option<&u64>) -> u64 {
///         let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
///         let now = elapsed.as_millis() as u64;
///         last.map_or(now, |last| now.max(*last))
///     }
/// }
///
/// let mut clock = WallClockMs;
/// assert_eq!(u64::MAX, clock.now(Some(&u64::MAX)));
/// ```
///
/// A wall clock in nanoseconds that gives each entry its own timestamp:
///
/// ```
/// use std::time::SystemTime;
/// use std::time::UNIX_EPOCH;
///
/// use openraft::timestamp::TimestampSource;
///
/// struct UniqueNanos;
///
/// impl TimestampSource<u64> for UniqueNanos {
///     fn now(&mut self, last: Option<&u64>) -> u64 {
///         let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
///         let now = elapsed.as_nanos() as u64;
///         last.map_or(now, |last| now.max(last.saturating_add(1)))
///     }
/// }
///
/// let mut clock = UniqueNanos;
/// let far_future = u64::MAX - 10;
/// assert_eq!(u64::MAX - 9, clock.now(Some(&far_future)));
/// ```
///
/// [`UnstartedRaft::with_timestamp_source()`]: crate::UnstartedRaft::with_timestamp_source
#[since(version = "0.10.3")]
pub trait TimestampSource<T>
where
    Self: OptionalSend + 'static,
    T: RaftTimestamp,
{
    /// Return the timestamp of the next entry.
    ///
    /// `last` is the greatest timestamp this node knows of in its log, or `None` if it knows
    /// none: in a batch, that of the previous entry. It covers the timestamps this node stored,
    /// the timestamp of the last entry of each batch it received, and, at startup, the timestamp
    /// of its last log entry.
    ///
    /// Return a value not less than `last`, so that timestamps do not decrease in log order. A
    /// smaller value, or one that does not compare with `last`, panics in debug builds; release
    /// builds store `last` in its place.
    #[since(version = "0.10.3")]
    fn now(&mut self, last: Option<&T>) -> T;
}
