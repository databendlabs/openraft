use std::fmt;
use std::marker::PhantomData;

use crate::RaftTypeConfig;
use crate::engine::EntryStamper;
use crate::entry::RaftEntry;
use crate::timestamp::TimestampSource;
use crate::timestamp::Timestamped;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::TimestampOf;

/// Stamps entries with the timestamps of a [`TimestampSource`].
pub(crate) struct Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Payload: Timestamped<Timestamp = TimestampOf<C>>,
{
    source: S,

    /// The greatest timestamp this node knows of in its log, the default if it knows none. While
    /// the leader stamps a batch, it is the timestamp of the previous entry.
    last: TimestampOf<C>,

    _p: PhantomData<fn() -> C>,
}

impl<C, S> Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Payload: Timestamped<Timestamp = TimestampOf<C>>,
{
    pub(crate) fn new(source: S) -> Self {
        Self {
            source,
            last: TimestampOf::<C>::default(),
            _p: PhantomData,
        }
    }

    /// Store `timestamp` in `entry`, and set `last` to it.
    fn store(&mut self, entry: &mut EntryOf<C>, timestamp: TimestampOf<C>) {
        entry.payload.set_timestamp(timestamp.clone());
        self.last = timestamp;
    }
}

/// Written by hand, because `S` need not implement `Debug`.
impl<C, S> fmt::Debug for Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Payload: Timestamped<Timestamp = TimestampOf<C>>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stamper").field("last", &self.last).finish_non_exhaustive()
    }
}

impl<C, S> EntryStamper<C> for Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Payload: Timestamped<Timestamp = TimestampOf<C>>,
    S: TimestampSource<TimestampOf<C>>,
{
    fn stamp_first(&mut self, entry: &mut EntryOf<C>) {
        let last = &self.last;
        let now = self.source.now(last);
        debug_assert!(
            now >= *last,
            "TimestampSource::now() returned {now}, less than last {last}"
        );

        let timestamp = at_least(now, last);
        self.store(entry, timestamp);
    }

    fn stamp_next(&mut self, entry: &mut EntryOf<C>) {
        // `stamp_first()` has set `last` to the timestamp of the first entry of the batch.
        let prev = &self.last;
        let next = self.source.next(prev);
        debug_assert!(
            next > *prev,
            "TimestampSource::next() returned {next}, not greater than the previous timestamp {prev}"
        );

        let timestamp = at_least(next, prev);
        self.store(entry, timestamp);
    }

    fn observe(&mut self, entry: &EntryOf<C>) {
        raise(&mut self.last, entry.payload.get_timestamp());
    }

    fn observe_snapshot(&mut self, meta: &SnapshotMetaOf<C>) {
        raise(&mut self.last, meta.last_timestamp.clone());
    }

    fn assert_ascending(&self, entries: &[EntryOf<C>]) {
        // Reading a timestamp clones it, so release builds skip the loop.
        if !cfg!(debug_assertions) {
            return;
        }

        let unset = TimestampOf::<C>::default();
        for pair in entries.windows(2) {
            let prev = pair[0].payload.get_timestamp();
            let timestamp = pair[1].payload.get_timestamp();
            if prev == unset || timestamp == unset {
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

/// Return `timestamp`, or `last` if `timestamp` is less than `last` or does not compare with it.
fn at_least<T>(timestamp: T, last: &T) -> T
where T: PartialOrd + Clone {
    if timestamp >= *last { timestamp } else { last.clone() }
}

/// Replace `last` with `timestamp` if `timestamp` is greater. An incomparable timestamp leaves
/// `last` as it is, and so does the default, which no timestamp is below.
fn raise<T>(last: &mut T, timestamp: T)
where T: PartialOrd {
    if timestamp > *last {
        *last = timestamp;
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

        raise(&mut last, 0.0);
        assert_eq!(0.0, last, "the default leaves the default as it is");

        raise(&mut last, 2.0);
        assert_eq!(2.0, last, "a timestamp above the default replaces it");

        raise(&mut last, 1.0);
        assert_eq!(2.0, last, "a smaller timestamp is ignored");

        raise(&mut last, f64::NAN);
        assert_eq!(2.0, last, "an incomparable timestamp is ignored");

        raise(&mut last, 0.0);
        assert_eq!(2.0, last, "the default is ignored");

        raise(&mut last, 3.0);
        assert_eq!(3.0, last);
    }
}
