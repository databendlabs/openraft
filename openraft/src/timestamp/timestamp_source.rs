use openraft_macros::since;

use crate::OptionalSend;
use crate::timestamp::RaftTimestamp;

/// Produces the timestamps that one Raft node stores in the entries it appends as leader.
///
/// Install a source with [`UnstartedRaft::with_timestamp_source()`]. The leader calls
/// [`now()`](Self::now) once for each batch of entries it appends, and stores the result in every
/// entry of the batch.
///
/// Each node needs its own instance, so that nodes in one process can run their own clocks.
/// `&mut self` lets a source keep state between calls.
///
/// # Examples
///
/// A wall clock in milliseconds since the Unix epoch, which never returns less than the greatest
/// timestamp in the log:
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
/// [`UnstartedRaft::with_timestamp_source()`]: crate::UnstartedRaft::with_timestamp_source
#[since(version = "0.10.3")]
pub trait TimestampSource<T>
where
    Self: OptionalSend + 'static,
    T: RaftTimestamp,
{
    /// Return the timestamp for the next batch of entries.
    ///
    /// `last` is the greatest timestamp this node knows of in its log, or `None` if it knows
    /// none. It covers the timestamps this node stored, the newest timestamp of each batch of
    /// entries it received, and, at startup, the timestamp of its last log entry.
    ///
    /// Return a value not less than `last`, so that timestamps do not decrease in log order. A
    /// smaller value, or one that does not compare with `last`, panics in debug builds; release
    /// builds store `last` in its place.
    #[since(version = "0.10.3")]
    fn now(&mut self, last: Option<&T>) -> T;
}
