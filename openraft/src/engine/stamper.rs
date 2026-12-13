use std::fmt;
use std::marker::PhantomData;

use crate::RaftTypeConfig;
use crate::engine::EntryStamper;
use crate::timestamp::TimestampSource;
use crate::timestamp::Timestamped;
use crate::type_config::alias::TimestampOf;

/// Stamps entries with the timestamps of a [`TimestampSource`].
pub(crate) struct Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Entry: Timestamped,
{
    source: S,

    /// The greatest timestamp this node knows of in its log.
    last: Option<TimestampOf<C>>,

    /// The timestamp that `now()` returned for the current batch, until the first entry of the
    /// batch takes it.
    first: Option<TimestampOf<C>>,

    _p: PhantomData<fn() -> C>,
}

impl<C, S> Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Entry: Timestamped,
{
    pub(crate) fn new(source: S) -> Self {
        Self {
            source,
            last: None,
            first: None,
            _p: PhantomData,
        }
    }
}

/// Written by hand, because `S` need not implement `Debug`.
impl<C, S> fmt::Debug for Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Entry: Timestamped,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stamper")
            .field("last", &self.last)
            .field("first", &self.first)
            .finish_non_exhaustive()
    }
}

impl<C, S> EntryStamper<C> for Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Entry: Timestamped,
    S: TimestampSource<TimestampOf<C>>,
{
    fn begin_batch(&mut self) {
        let now = self.source.now(self.last.as_ref());
        if let Some(last) = &self.last {
            debug_assert!(
                now >= *last,
                "TimestampSource::now() returned {now}, less than last {last}"
            );
        }

        self.first = Some(at_least(now, self.last.as_ref()));
    }

    fn stamp(&mut self, entry: &mut C::Entry) {
        // After the first entry of a batch, `last` is the timestamp of the previous entry.
        let timestamp = if let Some(first) = self.first.take() {
            first
        } else if let Some(prev) = &self.last {
            let next = self.source.next(prev);
            debug_assert!(
                next >= *prev,
                "TimestampSource::next() returned {next}, less than the previous timestamp {prev}"
            );
            at_least(next, Some(prev))
        } else {
            return;
        };

        entry.set_timestamp(timestamp.clone());
        self.last = Some(timestamp);
    }

    fn observe(&mut self, entries: &[C::Entry]) {
        let newest = entries.iter().rev().find_map(Timestamped::get_timestamp);
        if let Some(timestamp) = newest {
            raise(&mut self.last, timestamp);
        }
    }
}

/// Return `timestamp`, or `last` if `timestamp` is less than `last` or does not compare with it.
fn at_least<T>(timestamp: T, last: Option<&T>) -> T
where T: PartialOrd + Clone {
    match last {
        Some(last) if timestamp >= *last => timestamp,
        Some(last) => last.clone(),
        None => timestamp,
    }
}

/// Replace `last` with `timestamp` if `timestamp` is greater. An incomparable timestamp leaves
/// `last` as it is.
fn raise<T>(last: &mut Option<T>, timestamp: T)
where T: PartialOrd {
    if last.as_ref().is_none_or(|last| timestamp > *last) {
        *last = Some(timestamp);
    }
}

#[cfg(test)]
mod tests {
    use super::at_least;
    use super::raise;

    #[test]
    fn test_at_least_replaces_a_timestamp_less_than_last() {
        assert_eq!(5.0, at_least(5.0, None), "without last, any timestamp is kept");
        assert_eq!(5.0, at_least(5.0, Some(&3.0)));
        assert_eq!(5.0, at_least(5.0, Some(&5.0)), "a timestamp equal to last is kept");
        assert_eq!(5.0, at_least(3.0, Some(&5.0)), "a smaller timestamp is replaced");
        assert_eq!(
            5.0,
            at_least(f64::NAN, Some(&5.0)),
            "an incomparable timestamp is replaced"
        );
    }

    #[test]
    fn test_raise_keeps_the_greatest_timestamp() {
        let mut last = None;

        raise(&mut last, 2.0);
        assert_eq!(Some(2.0), last, "any timestamp replaces None");

        raise(&mut last, 1.0);
        assert_eq!(Some(2.0), last, "a smaller timestamp is ignored");

        raise(&mut last, f64::NAN);
        assert_eq!(Some(2.0), last, "an incomparable timestamp is ignored");

        raise(&mut last, 3.0);
        assert_eq!(Some(3.0), last);
    }
}
