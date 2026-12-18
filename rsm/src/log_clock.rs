use openraft::timestamp::RaftTimestamp;
use openraft_macros::since;

/// A state machine's log time: the greatest timestamp of the entries it has applied.
///
/// Pass the timestamp of each entry that [`RaftStateMachine::apply()`] receives to
/// [`advance()`](Self::advance), in log order. Every replica applies the same entries, so every
/// replica has the same log time at each log index, where each replica's own clock would differ.
///
/// Timestamps in the log do not decrease, except in the cases that [entry timestamps] lists, such
/// as an entry that carries no timestamp and returns the default. Keeping the greatest keeps log
/// time from going back in those cases.
///
/// Keep the clock with the state machine's data and in its snapshots, and set
/// [`SnapshotMeta::last_timestamp`] to [`now()`](Self::now) in [`build_snapshot()`]. With the
/// `serde` feature, the clock serializes as its timestamp.
///
/// The clock needs only [`RaftTimestamp`], so it works with any timestamp type, such as a plain
/// `u64`.
///
/// # Examples
///
/// ```
/// use openraft_rsm::LogClock;
/// use openraft_rsm::Nanos;
///
/// let mut clock = LogClock::<Nanos>::default();
/// assert_eq!(Nanos(5), clock.advance(Nanos(5)));
///
/// // An entry without a timestamp, or with a lower one, leaves log time as it is.
/// assert_eq!(Nanos(5), clock.advance(Nanos::default()));
/// assert_eq!(Nanos(5), clock.advance(Nanos(3)));
///
/// assert_eq!(Nanos(8), clock.advance(Nanos(8)));
/// assert_eq!(Nanos(8), clock.now());
/// ```
///
/// [`RaftStateMachine::apply()`]: openraft::storage::RaftStateMachine::apply
/// [`SnapshotMeta::last_timestamp`]: openraft::storage::SnapshotMeta::last_timestamp
/// [`build_snapshot()`]: openraft::storage::RaftSnapshotBuilder::build_snapshot
/// [entry timestamps]: openraft::docs::data::entry_timestamp#reading-timestamps
#[since(version = "0.10.3")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
// `RaftTimestamp` already requires serde under `openraft/serde`; a derived bound would repeat it,
// and stable rustc rejects the two as ambiguous (E0283).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent, bound = ""))]
pub struct LogClock<T>
where T: RaftTimestamp
{
    now: T,
}

impl<T> LogClock<T>
where T: RaftTimestamp
{
    /// Create a clock at log time `now`, such as one restored from the state machine's storage.
    #[since(version = "0.10.3")]
    pub fn new(now: T) -> Self {
        Self { now }
    }

    /// Raise log time to `timestamp` if it is greater, and return log time.
    ///
    /// A timestamp that is not greater, such as the default of an entry that carries none, or one
    /// that does not compare with log time, leaves log time as it is.
    #[since(version = "0.10.3")]
    pub fn advance(&mut self, timestamp: T) -> T {
        if timestamp > self.now {
            self.now = timestamp;
        }
        self.now.clone()
    }

    /// Return log time: the greatest timestamp passed to [`advance()`](Self::advance), or the
    /// time the clock was created at if that is greater.
    #[since(version = "0.10.3")]
    pub fn now(&self) -> T {
        self.now.clone()
    }
}

#[cfg(test)]
mod tests {
    use crate::LogClock;
    use crate::Nanos;

    #[test]
    fn test_advance_keeps_the_greatest_timestamp() {
        let mut clock = LogClock::<Nanos>::default();
        assert_eq!(Nanos::default(), clock.now());

        assert_eq!(Nanos(5), clock.advance(Nanos(5)));
        assert_eq!(Nanos(5), clock.advance(Nanos(5)));
        assert_eq!(Nanos(5), clock.advance(Nanos(4)));
        assert_eq!(Nanos(5), clock.advance(Nanos::default()));
        assert_eq!(Nanos(9), clock.advance(Nanos(9)));
        assert_eq!(Nanos(9), clock.now());
    }

    #[test]
    fn test_new_starts_at_the_given_time() {
        let mut clock = LogClock::new(Nanos(7));
        assert_eq!(Nanos(7), clock.now());
        assert_eq!(Nanos(7), clock.advance(Nanos(6)));
        assert_eq!(Nanos(8), clock.advance(Nanos(8)));
    }

    #[test]
    fn test_plain_u64_timestamps() {
        let mut clock = LogClock::<u64>::default();
        assert_eq!(3, clock.advance(3));
        assert_eq!(3, clock.advance(0));
    }

    /// A clock is stored and sent as its timestamp.
    #[cfg(feature = "serde")]
    #[test]
    fn test_serialized_as_its_timestamp() {
        let clock = LogClock::new(Nanos(1234));

        assert_eq!("1234", serde_json::to_string(&clock).unwrap());
        assert_eq!(clock, serde_json::from_str::<LogClock<Nanos>>("1234").unwrap());

        let bytes = bincode::serialize(&clock).unwrap();
        assert_eq!(vec![0xd2, 0x04, 0, 0, 0, 0, 0, 0], bytes);
        assert_eq!(clock, bincode::deserialize::<LogClock<Nanos>>(&bytes).unwrap());
    }
}
