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

    /// The greatest timestamp this node has seen in its log.
    last: Option<TimestampOf<C>>,

    /// The timestamp of the current batch, read by the latest `begin_batch()`.
    batch: Option<TimestampOf<C>>,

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
            batch: None,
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
            .field("batch", &self.batch)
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
        raise(&mut self.last, now.clone());
        self.batch = Some(now);
    }

    fn stamp(&mut self, entry: &mut C::Entry) {
        if let Some(now) = &self.batch {
            entry.set_timestamp(now.clone());
        }
    }

    fn observe(&mut self, entry: &C::Entry) {
        if let Some(timestamp) = entry.get_timestamp() {
            raise(&mut self.last, timestamp);
        }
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
    use super::raise;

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
