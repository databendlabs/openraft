use std::fmt;

use crate::RaftTypeConfig;
use crate::timestamp::TimestampSource;
use crate::type_config::alias::TimestampOf;

/// Stamps leader entries using a [`TimestampSource`] and the node's timestamp watermark.
pub(crate) struct LogClock<C>
where C: RaftTypeConfig
{
    source: Box<dyn TimestampSource<TimestampOf<C>>>,
}

impl<C> LogClock<C>
where C: RaftTypeConfig
{
    pub(crate) fn new<S>(source: S) -> Self
    where S: TimestampSource<TimestampOf<C>> {
        Self {
            source: Box::new(source),
        }
    }

    /// Return the timestamp of the first entry of a batch, no less than `last`.
    pub(crate) fn now(&mut self, last: &TimestampOf<C>) -> TimestampOf<C> {
        let now = self.source.now(last);
        debug_assert!(
            now >= *last,
            "TimestampSource::now() returned {now}, less than last {last}"
        );

        at_least(now, last)
    }

    /// Return the timestamp of a later entry of the batch, greater than `prev` for a valid source.
    pub(crate) fn next(&mut self, prev: &TimestampOf<C>) -> TimestampOf<C> {
        let next = self.source.next(prev);
        debug_assert!(
            next > *prev,
            "TimestampSource::next() returned {next}, not greater than the previous timestamp {prev}"
        );

        at_least(next, prev)
    }
}

/// Written by hand, because the source need not implement `Debug`.
impl<C> fmt::Debug for LogClock<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogClock").finish_non_exhaustive()
    }
}

/// Return `timestamp`, or `last` if `timestamp` is less than `last` or does not compare with it.
fn at_least<T>(timestamp: T, last: &T) -> T
where T: PartialOrd + Clone {
    if timestamp >= *last { timestamp } else { last.clone() }
}

#[cfg(test)]
mod tests {
    use super::at_least;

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
}
