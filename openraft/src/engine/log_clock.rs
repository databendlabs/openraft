use std::fmt;

use crate::RaftTypeConfig;
use crate::timestamp::TimestampSource;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::TimestampOf;

/// Gives out the timestamps of the entries this node appends as leader, and keeps the greatest
/// timestamp this node knows of in its log.
///
/// The timestamps come from a [`TimestampSource`], and `last` keeps them from going back: the
/// first timestamp of a batch is at least `last`, and each later one is greater than the one
/// before it.
pub(crate) struct LogClock<C>
where C: RaftTypeConfig
{
    source: Box<dyn TimestampSource<TimestampOf<C>>>,

    /// The greatest timestamp this node knows of in its log, the default if it knows none. While
    /// the leader stamps a batch, it is the timestamp of the previous entry.
    last: TimestampOf<C>,
}

impl<C> LogClock<C>
where C: RaftTypeConfig
{
    pub(crate) fn new<S>(source: S) -> Self
    where S: TimestampSource<TimestampOf<C>> {
        Self {
            source: Box::new(source),
            last: TimestampOf::<C>::default(),
        }
    }

    /// Return the timestamp of the first entry of a batch, [`TimestampSource::now()`], which must
    /// not be less than `last`, and set `last` to it.
    pub(crate) fn now(&mut self) -> TimestampOf<C> {
        let last = &self.last;
        let now = self.source.now(last);
        debug_assert!(
            now >= *last,
            "TimestampSource::now() returned {now}, less than last {last}"
        );

        self.last = at_least(now, last);
        self.last.clone()
    }

    /// Return the timestamp of a later entry of the batch, [`TimestampSource::next()`] of `last`,
    /// the timestamp of the previous entry, which it must be greater than, and set `last` to it.
    pub(crate) fn next(&mut self) -> TimestampOf<C> {
        // `now()` has set `last` to the timestamp of the first entry of the batch.
        let prev = &self.last;
        let next = self.source.next(prev);
        debug_assert!(
            next > *prev,
            "TimestampSource::next() returned {next}, not greater than the previous timestamp {prev}"
        );

        self.last = at_least(next, prev);
        self.last.clone()
    }

    /// Raise `last` to `timestamp`, that of an entry or a snapshot this node received or holds.
    pub(crate) fn observe(&mut self, timestamp: &TimestampOf<C>) {
        raise(&mut self.last, timestamp);
    }

    /// In debug builds, panic if an entry of `entries`, a batch that this node received, has a
    /// timestamp less than that of the entry before it, when neither is the default.
    ///
    /// An entry without a timestamp, which holds the default, ends the comparison: a leader
    /// without a source wrote it, and a node that restarts on a log ending in such an entry no
    /// longer knows `last`. Release builds check nothing.
    pub(crate) fn assert_ascending(entries: &[EntryOf<C>]) {
        if !cfg!(debug_assertions) {
            return;
        }

        let unset = TimestampOf::<C>::default();
        for pair in entries.windows(2) {
            let prev = &pair[0].timestamp;
            let timestamp = &pair[1].timestamp;
            if *prev == unset || *timestamp == unset {
                continue;
            }
            assert!(
                timestamp >= prev,
                "received entry {} has timestamp {timestamp}, less than {prev} of the entry before it",
                pair[1].log_id()
            );
        }
    }
}

/// Written by hand, because the source need not implement `Debug`.
impl<C> fmt::Debug for LogClock<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogClock").field("last", &self.last).finish_non_exhaustive()
    }
}

/// Return `timestamp`, or `last` if `timestamp` is less than `last` or does not compare with it.
fn at_least<T>(timestamp: T, last: &T) -> T
where T: PartialOrd + Clone {
    if timestamp >= *last { timestamp } else { last.clone() }
}

/// Replace `last` with `timestamp` if `timestamp` is greater. An incomparable timestamp leaves
/// `last` as it is, and so does the default, which no timestamp is below.
fn raise<T>(last: &mut T, timestamp: &T)
where T: PartialOrd + Clone {
    if *timestamp > *last {
        *last = timestamp.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::at_least;
    use super::raise;

    #[test]
    fn test_at_least_replaces_a_timestamp_less_than_last() {
        assert_eq!(
            5.0,
            at_least(5.0, &0.0),
            "the default last keeps any timestamp above it"
        );
        assert_eq!(5.0, at_least(5.0, &3.0));
        assert_eq!(5.0, at_least(5.0, &5.0), "a timestamp equal to last is kept");
        assert_eq!(5.0, at_least(3.0, &5.0), "a smaller timestamp is replaced");
        assert_eq!(5.0, at_least(f64::NAN, &5.0), "an incomparable timestamp is replaced");
        assert_eq!(0.0, at_least(f64::NAN, &0.0), "also when last is the default");
    }

    #[test]
    fn test_raise_keeps_the_greatest_timestamp() {
        let mut last = f64::default();

        raise(&mut last, &0.0);
        assert_eq!(0.0, last, "the default leaves the default as it is");

        raise(&mut last, &2.0);
        assert_eq!(2.0, last, "a timestamp above the default replaces it");

        raise(&mut last, &1.0);
        assert_eq!(2.0, last, "a smaller timestamp is ignored");

        raise(&mut last, &f64::NAN);
        assert_eq!(2.0, last, "an incomparable timestamp is ignored");

        raise(&mut last, &0.0);
        assert_eq!(2.0, last, "the default is ignored");

        raise(&mut last, &3.0);
        assert_eq!(3.0, last);
    }
}
