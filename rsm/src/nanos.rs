use std::fmt;
use std::time::Duration;

use openraft_macros::since;

use crate::LogTime;

/// Nanoseconds since an origin that the timestamp source chooses.
///
/// A wall-clock source counts from the Unix epoch, and a `u64` of nanoseconds then lasts until
/// the year 2554. `Nanos(0)`, the default, is the origin and stands for no timestamp. With the
/// `serde` feature, it serializes as its `u64`.
///
/// A timestamp source must give each later entry of a batch a greater timestamp, at least one
/// nanosecond more. Log time therefore runs ahead of the clock only while a cluster writes more
/// than about 10^9 entries per second; in milliseconds that would start near 1,000.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use openraft_rsm::LogTime;
/// use openraft_rsm::Nanos;
///
/// let deadline = Nanos(1_000).saturating_add(Duration::from_micros(2));
/// assert_eq!(Nanos(3_000), deadline);
/// assert_eq!(Duration::from_nanos(500), deadline.saturating_duration_since(Nanos(2_500)));
/// assert_eq!(Duration::ZERO, Nanos(2_500).saturating_duration_since(deadline));
/// ```
#[since(version = "0.10.3")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct Nanos(pub u64);

impl fmt::Display for Nanos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}ns", self.0)
    }
}

impl LogTime for Nanos {
    const UNIT: Duration = Duration::from_nanos(1);

    fn saturating_add(self, d: Duration) -> Self {
        let d = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        Nanos(self.0.saturating_add(d))
    }

    fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::LogTime;
    use crate::Nanos;

    #[test]
    fn test_saturating_add() {
        assert_eq!(Nanos(3), Nanos(1).saturating_add(Duration::from_nanos(2)));
        assert_eq!(
            Nanos(u64::MAX),
            Nanos(u64::MAX - 1).saturating_add(Duration::from_nanos(2))
        );

        // `Duration::MAX` holds more nanoseconds than a `u64`.
        assert_eq!(Nanos(u64::MAX), Nanos(0).saturating_add(Duration::MAX));
    }

    #[test]
    fn test_saturating_duration_since() {
        assert_eq!(Duration::from_nanos(7), Nanos(10).saturating_duration_since(Nanos(3)));
        assert_eq!(Duration::ZERO, Nanos(3).saturating_duration_since(Nanos(3)));
        assert_eq!(Duration::ZERO, Nanos(3).saturating_duration_since(Nanos(10)));
        assert_eq!(
            Duration::from_nanos(u64::MAX),
            Nanos(u64::MAX).saturating_duration_since(Nanos::default())
        );
    }

    #[test]
    fn test_unit_and_default() {
        assert_eq!(Duration::from_nanos(1), Nanos::UNIT);
        assert_eq!(Nanos(1), Nanos::default().saturating_add(Nanos::UNIT));
        assert_eq!(Nanos(0), Nanos::default());
        assert!(Nanos::default() < Nanos(1));
    }

    #[test]
    fn test_display() {
        assert_eq!("1234ns", Nanos(1234).to_string());
    }

    /// `Nanos` is stored and sent as its `u64`.
    #[cfg(feature = "serde")]
    #[test]
    fn test_serialized_as_u64() {
        assert_eq!("1234", serde_json::to_string(&Nanos(1234)).unwrap());
        assert_eq!(Nanos(1234), serde_json::from_str::<Nanos>("1234").unwrap());

        let bytes = bincode::serialize(&Nanos(1234)).unwrap();
        assert_eq!(vec![0xd2, 0x04, 0, 0, 0, 0, 0, 0], bytes);
        assert_eq!(bincode::serialize(&1234_u64).unwrap(), bytes);
        assert_eq!(Nanos(1234), bincode::deserialize::<Nanos>(&bytes).unwrap());
    }
}
