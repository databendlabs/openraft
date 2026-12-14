use std::fmt;
use std::marker::PhantomData;

use crate::RaftTypeConfig;
use crate::engine::EntryStamper;
use crate::entry::RaftEntry;
use crate::timestamp::TimestampSource;
use crate::timestamp::Timestamped;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::TimestampOf;

/// Stamps entries with the timestamps of a [`TimestampSource`].
pub(crate) struct Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Entry: Timestamped<Timestamp = TimestampOf<C>>,
{
    source: S,

    /// The greatest timestamp this node knows of in its log. While the leader stamps a batch, it
    /// is the timestamp of the previous entry.
    last: Option<TimestampOf<C>>,

    _p: PhantomData<fn() -> C>,
}

impl<C, S> Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Entry: Timestamped<Timestamp = TimestampOf<C>>,
{
    pub(crate) fn new(source: S) -> Self {
        Self {
            source,
            last: None,
            _p: PhantomData,
        }
    }

    /// Store `timestamp` in `entry`, and set `last` to it.
    fn store(&mut self, entry: &mut C::Entry, timestamp: TimestampOf<C>) {
        entry.set_timestamp(timestamp.clone());
        self.last = Some(timestamp);
    }
}

/// Written by hand, because `S` need not implement `Debug`.
impl<C, S> fmt::Debug for Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Entry: Timestamped<Timestamp = TimestampOf<C>>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stamper").field("last", &self.last).finish_non_exhaustive()
    }
}

impl<C, S> EntryStamper<C> for Stamper<C, S>
where
    C: RaftTypeConfig,
    C::Entry: Timestamped<Timestamp = TimestampOf<C>>,
    S: TimestampSource<TimestampOf<C>>,
{
    fn stamp_first(&mut self, entry: &mut C::Entry) {
        let now = self.source.now(self.last.as_ref());
        if let Some(last) = &self.last {
            debug_assert!(
                now >= *last,
                "TimestampSource::now() returned {now}, less than last {last}"
            );
        }

        let timestamp = at_least(now, self.last.as_ref());
        self.store(entry, timestamp);
    }

    fn stamp_next(&mut self, entry: &mut C::Entry) {
        // The first entry of the batch has set `last`.
        let Some(prev) = &self.last else {
            return;
        };

        let next = self.source.next(prev);
        debug_assert!(
            next > *prev,
            "TimestampSource::next() returned {next}, not greater than the previous timestamp {prev}"
        );

        let timestamp = at_least(next, Some(prev));
        self.store(entry, timestamp);
    }

    fn observe(&mut self, entry: &C::Entry) {
        if let Some(timestamp) = entry.get_timestamp() {
            raise(&mut self.last, timestamp);
        }
    }

    fn observe_snapshot(&mut self, meta: &SnapshotMetaOf<C>) {
        if let Some(timestamp) = &meta.last_timestamp {
            raise(&mut self.last, timestamp.clone());
        }
    }

    fn assert_ascending(&self, entries: &[C::Entry]) {
        // Reading a timestamp clones it, so release builds skip the loop.
        if !cfg!(debug_assertions) {
            return;
        }

        for pair in entries.windows(2) {
            let (Some(prev), Some(timestamp)) = (pair[0].get_timestamp(), pair[1].get_timestamp()) else {
                continue;
            };
            assert!(
                timestamp >= prev,
                "received entry {} has timestamp {timestamp}, less than {prev} of the entry before it",
                pair[1].log_id()
            );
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
