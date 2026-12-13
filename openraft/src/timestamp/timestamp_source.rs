use openraft_macros::since;

use crate::OptionalSend;
use crate::timestamp::RaftTimestamp;

/// Produces the timestamps that one Raft node stores in the entries it appends as leader.
///
/// Install a source with [`UnstartedRaft::with_timestamp_source()`]. For each batch of entries it
/// appends, the leader stamps the first entry with [`now()`](Self::now), which reads the wall clock
/// or another time oracle. It stamps each later entry with [`next()`](Self::next) of the previous
/// entry's timestamp, which reads no clock, so a batch costs one reading.
///
/// Each node needs its own instance, so that nodes in one process can run their own clocks.
/// `&mut self` lets a source keep state between calls.
///
/// # Examples
///
/// A wall clock in milliseconds since the Unix epoch. The first entry of a batch may repeat the
/// timestamp of the entry before it, and the entries of a batch increase by 1 ms:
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
///
///     fn next(&mut self, prev: &u64) -> u64 {
///         prev + 1
///     }
/// }
///
/// let mut clock = WallClockMs;
/// assert_eq!(u64::MAX - 1, clock.now(Some(&(u64::MAX - 1))));
/// assert_eq!(8, clock.next(&7));
/// ```
///
/// A wall clock in nanoseconds that gives every entry its own timestamp, across batches too:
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
///         last.map_or(now, |last| now.max(last + 1))
///     }
///
///     fn next(&mut self, prev: &u64) -> u64 {
///         prev + 1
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
    /// Return the timestamp of the first entry of the next batch, from the wall clock or another
    /// time oracle.
    ///
    /// `last` is the greatest timestamp this node knows of in its log, or `None` if it knows
    /// none. It covers the timestamps this node stored, the timestamp of the last entry of each
    /// batch it received, and, at startup, the timestamp of its last log entry.
    ///
    /// Return a value not less than `last`, so that timestamps do not decrease in log order. A
    /// smaller value, or one that does not compare with `last`, panics in debug builds; release
    /// builds store `last` in its place.
    #[since(version = "0.10.3")]
    fn now(&mut self, last: Option<&T>) -> T;

    /// Return the timestamp of the entry that follows, in the same batch, an entry stamped `prev`.
    ///
    /// The leader calls it in a tight loop over the entries of a batch, so it should read no
    /// clock: derive the result from `prev`, such as `prev + 1` in the unit of the timestamp.
    ///
    /// Return a value greater than `prev`. Any other value panics in debug builds; release builds
    /// store `prev` in place of a smaller or incomparable value.
    #[since(version = "0.10.3")]
    fn next(&mut self, prev: &T) -> T;
}
