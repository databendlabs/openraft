use std::ops::Add;
use std::ops::AddAssign;
use std::ops::Sub;
use std::ops::SubAssign;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::de::value::I64Deserializer;
use serde::de::value::U64Deserializer;

use super::SerdeInstant;
use crate::Instant;
use crate::engine::testing::UTConfig;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::SerdeInstantOf;

const HOUR: u64 = 3_600;

const DAY: u64 = 86_400;

/// An instant of a clock that counts a `Duration` from its start, and whose `now()` is always
/// `NOW_SECS` seconds. It cannot represent a time before its start or past `Duration::MAX`, and its
/// operators panic there, as those of a platform clock do.
#[derive(Debug, Clone, Copy)]
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct TestInstant<const NOW_SECS: u64>(Duration);

/// A clock that started a day ago.
type StartedDayAgo = TestInstant<DAY>;

/// A clock that cannot represent a time more than a day from now.
type EndsInDay = TestInstant<{ u64::MAX - DAY }>;

/// A clock that can represent any time within 292 billion years of now, so its range covers every
/// `u64` count of nanoseconds since the Unix epoch.
type WideRange = TestInstant<{ u64::MAX / 2 }>;

impl<const NOW_SECS: u64> Add<Duration> for TestInstant<NOW_SECS> {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self {
        Self(self.0 + rhs)
    }
}

impl<const NOW_SECS: u64> AddAssign<Duration> for TestInstant<NOW_SECS> {
    fn add_assign(&mut self, rhs: Duration) {
        self.0 += rhs;
    }
}

impl<const NOW_SECS: u64> Sub<Duration> for TestInstant<NOW_SECS> {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self {
        Self(self.0 - rhs)
    }
}

impl<const NOW_SECS: u64> Sub for TestInstant<NOW_SECS> {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Duration {
        self.0.saturating_sub(rhs.0)
    }
}

impl<const NOW_SECS: u64> SubAssign<Duration> for TestInstant<NOW_SECS> {
    fn sub_assign(&mut self, rhs: Duration) {
        self.0 -= rhs;
    }
}

impl<const NOW_SECS: u64> Instant for TestInstant<NOW_SECS> {
    fn now() -> Self {
        Self(Duration::from_secs(NOW_SECS))
    }

    fn checked_add(&self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }

    fn checked_sub(&self, duration: Duration) -> Option<Self> {
        self.0.checked_sub(duration).map(Self)
    }
}

/// The system clock's current time, in nanoseconds since the Unix epoch, signed so that tests can
/// subtract from it.
fn system_nanos() -> i128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as i128
}

/// The encoding is an unsigned integer: encoding writes one, and decoding rejects a signed integer
/// even when its value is in range.
#[test]
fn test_wire_type() {
    tracing::info!("encoding writes a JSON unsigned integer, not a float, a string, or a negative number");
    {
        let json = serde_json::to_string(&SerdeInstant::new(StartedDayAgo::now())).unwrap();
        let nanos = serde_json::from_str::<u64>(&json);
        assert!(nanos.is_ok(), "{json}: {nanos:?}");
    }

    let nanos = u64::try_from(system_nanos()).unwrap();
    tracing::info!(nanos, "decoding reads the time as a u64, and rejects it as an i64");
    {
        let decoded =
            SerdeInstant::<StartedDayAgo>::deserialize(U64Deserializer::<serde::de::value::Error>::new(nanos));
        assert!(decoded.is_ok(), "{decoded:?}");

        let signed = i64::try_from(nanos).unwrap();
        let err = SerdeInstant::<StartedDayAgo>::deserialize(I64Deserializer::<serde::de::value::Error>::new(signed))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("invalid type: integer `{signed}`, expected a u64 count of nanoseconds since the Unix epoch")
        );
    }
}

/// Encoding writes the system clock's time, shifted by the instant's offset from the runtime's now,
/// in nanoseconds. The runtime's clock stays at its now, so the system clock's readings before and
/// after the encoding bound the result.
#[test]
fn test_serialize_offset_from_now() {
    let now = StartedDayAgo::now();
    let hour = Duration::from_secs(HOUR);
    let hour_nanos = hour.as_nanos() as i128;
    let encode = |instant: StartedDayAgo| {
        let before = system_nanos();
        let json = serde_json::to_string(&SerdeInstant::new(instant)).unwrap();
        let after = system_nanos();
        (before..=after, i128::from(serde_json::from_str::<u64>(&json).unwrap()))
    };

    tracing::info!(
        ?now,
        "an instant an hour before now encodes as the system clock's time an hour ago"
    );
    {
        let (system, nanos) = encode(now - hour);
        let expected = system.start() - hour_nanos..=system.end() - hour_nanos;
        assert!(expected.contains(&nanos), "{nanos} not in {expected:?}");
    }

    tracing::info!(
        ?now,
        "an instant an hour after now encodes as the system clock's time in an hour"
    );
    {
        let (system, nanos) = encode(now + hour);
        let expected = system.start() + hour_nanos..=system.end() + hour_nanos;
        assert!(expected.contains(&nanos), "{nanos} not in {expected:?}");
    }
}

/// Decoding shifts the runtime's now by the time's offset from the system clock's time. The
/// runtime's clock stays at its now, so the system clock's readings before and after the decoding
/// bound the result.
#[test]
fn test_deserialize_offset_from_now() {
    let now_nanos = StartedDayAgo::now().0.as_nanos() as i128;
    let hour_nanos = Duration::from_secs(HOUR).as_nanos() as i128;
    let decode = |nanos: i128| {
        let before = system_nanos();
        let decoded = serde_json::from_str::<SerdeInstant<StartedDayAgo>>(&nanos.to_string()).unwrap();
        let after = system_nanos();
        (before..=after, decoded.into_inner().0.as_nanos() as i128)
    };

    tracing::info!(now_nanos, "a time an hour ago decodes as an instant an hour before now");
    {
        let nanos = system_nanos() - hour_nanos;
        let (system, decoded) = decode(nanos);
        let expected = now_nanos + nanos - system.end()..=now_nanos + nanos - system.start();
        assert!(expected.contains(&decoded), "{decoded} not in {expected:?}");
    }

    tracing::info!(now_nanos, "a time in an hour decodes as an instant an hour after now");
    {
        let nanos = system_nanos() + hour_nanos;
        let (system, decoded) = decode(nanos);
        let expected = now_nanos + nanos - system.end()..=now_nanos + nanos - system.start();
        assert!(expected.contains(&decoded), "{decoded} not in {expected:?}");
    }
}

/// With both clocks live, a round trip shifts a value by how far one clock moved between the two
/// conversions, less how far the other moved, because each conversion reads both clocks. Readings
/// of both clocks before and after the round trip bound the shift.
#[test]
fn test_round_trip_with_runtime_clock() {
    let nanos_since = |later: InstantOf<UTConfig>, earlier: InstantOf<UTConfig>| (later - earlier).as_nanos() as i128;

    tracing::info!(
        "an instant's round trip moves it later by at most the runtime clock's movement, \
         and earlier by at most the system clock's"
    );
    {
        let system_before = system_nanos();
        let instant = UTConfig::<()>::now();
        let json = serde_json::to_string(&SerdeInstant::new(instant)).unwrap();
        let decoded = *serde_json::from_str::<SerdeInstantOf<UTConfig>>(&json).unwrap();
        let runtime_after = UTConfig::<()>::now();
        let system_after = system_nanos();

        let shift = if decoded >= instant {
            nanos_since(decoded, instant)
        } else {
            -nanos_since(instant, decoded)
        };
        let expected = -(system_after - system_before)..=nanos_since(runtime_after, instant);
        assert!(expected.contains(&shift), "{shift} not in {expected:?}");
    }

    let nanos: u64 = 1_721_829_051_211_301_916;
    tracing::info!(
        nanos,
        "a time's round trip moves it later by at most the system clock's movement, \
         and earlier by at most the runtime clock's"
    );
    {
        let system_before = system_nanos();
        let runtime_before = UTConfig::<()>::now();
        let decoded = serde_json::from_str::<SerdeInstantOf<UTConfig>>(&nanos.to_string()).unwrap();
        let encoded = serde_json::from_str::<u64>(&serde_json::to_string(&decoded).unwrap()).unwrap();
        let runtime_after = UTConfig::<()>::now();
        let system_after = system_nanos();

        let shift = i128::from(encoded) - i128::from(nanos);
        let expected = -nanos_since(runtime_after, runtime_before)..=system_after - system_before;
        assert!(expected.contains(&shift), "{shift} not in {expected:?}");
    }
}

/// Decoding returns an error for a time that the runtime's clock cannot represent, before or after
/// now.
#[test]
fn test_deserialize_out_of_clock_range() {
    let now_nanos = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()).unwrap();
    let is_clock_range_error = |e: &serde_json::Error| e.to_string().contains("of the runtime's clock");

    tracing::info!(
        now_nanos,
        "a clock that started a day ago decodes now, but cannot represent the Unix epoch"
    );
    {
        let decoded = serde_json::from_str::<SerdeInstant<StartedDayAgo>>(&now_nanos.to_string());
        assert!(decoded.is_ok(), "{decoded:?}");

        let err = serde_json::from_str::<SerdeInstant<StartedDayAgo>>("0").unwrap_err();
        assert!(is_clock_range_error(&err), "{err}");
    }

    tracing::info!(
        now_nanos,
        "a clock that ends in a day decodes now, but cannot represent i64::MAX ns, in 2262"
    );
    {
        let decoded = serde_json::from_str::<SerdeInstant<EndsInDay>>(&now_nanos.to_string());
        assert!(decoded.is_ok(), "{decoded:?}");

        let err = serde_json::from_str::<SerdeInstant<EndsInDay>>(&i64::MAX.to_string()).unwrap_err();
        assert!(is_clock_range_error(&err), "{err}");
    }
}

/// Encoding returns an error for an instant whose wall-clock time `SystemTime` cannot represent,
/// before or after now.
#[test]
fn test_serialize_out_of_system_time_range() {
    tracing::info!("now encodes, but SystemTime cannot represent an instant about Duration::MAX after it");
    {
        let now = SerdeInstant::new(StartedDayAgo::now());
        assert!(serde_json::to_string(&now).is_ok());

        let far: SerdeInstant<StartedDayAgo> = SerdeInstant::new(TestInstant(Duration::MAX));
        let err = serde_json::to_string(&far).unwrap_err();
        assert_eq!(err.to_string(), "time out of range");
    }

    tracing::info!("now encodes, but SystemTime cannot represent an instant about Duration::MAX before it");
    {
        let now = SerdeInstant::new(EndsInDay::now());
        assert!(serde_json::to_string(&now).is_ok());

        let far: SerdeInstant<EndsInDay> = SerdeInstant::new(TestInstant(Duration::ZERO));
        let err = serde_json::to_string(&far).unwrap_err();
        assert_eq!(err.to_string(), "time out of range");
    }
}

/// Encoding and decoding share a range that ends at `i64::MAX` nanoseconds since the Unix epoch,
/// in year 2262. Decoding rejects a later time even when the runtime's clock can represent it.
#[test]
fn test_out_of_encoding_range() {
    let max = i64::MAX as u64;
    let decode = |nanos: u64| {
        let deserializer = U64Deserializer::<serde::de::value::Error>::new(nanos);
        SerdeInstant::<WideRange>::deserialize(deserializer)
    };

    tracing::info!(max, "decoding accepts the end of the range, and rejects any later time");
    {
        let decoded = decode(max);
        assert!(decoded.is_ok(), "{decoded:?}");

        for nanos in [max + 1, u64::MAX] {
            let err = decode(nanos).unwrap_err();
            assert_eq!(err.to_string(), "time out of range", "decoding {nanos}");
        }
    }

    tracing::info!(
        max,
        "encoding accepts a time a day before the end of the range, and rejects one a day after it; \
         the system clock moves far less between decoding and encoding"
    );
    {
        let day = Duration::from_secs(DAY);
        let end = decode(max).unwrap().into_inner();

        let encoded = serde_json::to_string(&SerdeInstant::new(end - day));
        assert!(encoded.is_ok(), "{encoded:?}");

        let err = serde_json::to_string(&SerdeInstant::new(end + day)).unwrap_err();
        assert_eq!(err.to_string(), "time out of range");
    }
}
