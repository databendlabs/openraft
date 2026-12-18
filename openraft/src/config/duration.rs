//! Human-readable [`Duration`] parsing and serde helpers for [`Config`](crate::Config).

use std::fmt;
use std::time::Duration;

const NANOS_PER_SEC: u128 = 1_000_000_000;

/// Why a duration string failed to parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParseDurationError {
    invalid: String,
    reason: &'static str,
}

impl ParseDurationError {
    fn new(invalid: &str, reason: &'static str) -> Self {
        Self {
            invalid: invalid.to_string(),
            reason,
        }
    }
}

impl fmt::Display for ParseDurationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid duration {:?}: {}", self.invalid, self.reason)
    }
}

impl std::error::Error for ParseDurationError {}

/// Parse a duration string with a unit suffix, such as `"5s"`, `"100 ms"`, or `"1.5s"`.
///
/// Accepts integer or decimal notation with optional whitespace between the number and unit.
/// Supported units: `ns`, `us` (or `µs`), `ms`, `s`, `m`, `h`.
pub(crate) fn parse_duration(src: &str) -> Result<Duration, ParseDurationError> {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return Err(ParseDurationError::new(
            src,
            "expected a duration like '5s' or '100 ms'",
        ));
    }

    let split = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .ok_or_else(|| ParseDurationError::new(src, "missing unit suffix (expected ns, us, ms, s, m, or h)"))?;

    let (num_str, unit_raw) = trimmed.split_at(split);
    let unit = unit_raw.trim();

    let unit_ns: u128 = match unit {
        "ns" => 1,
        "us" | "µs" => 1_000,
        "ms" => 1_000_000,
        "s" => NANOS_PER_SEC,
        "m" => 60 * NANOS_PER_SEC,
        "h" => 3_600 * NANOS_PER_SEC,
        _ => {
            return Err(ParseDurationError::new(
                src,
                "expected a duration like '5s' or '100 ms' (units: ns, us, ms, s, m, h)",
            ));
        }
    };

    let (int_str, frac_str) = match num_str.split_once('.') {
        Some((int_part, frac_part)) => {
            if frac_part.contains('.') {
                return Err(ParseDurationError::new(src, "invalid number"));
            }
            (int_part, frac_part)
        }
        None => (num_str, ""),
    };

    if int_str.is_empty() && frac_str.is_empty() {
        return Err(ParseDurationError::new(src, "missing numeric value"));
    }

    let int_val: u128 = if int_str.is_empty() {
        0
    } else {
        int_str.parse::<u128>().map_err(|_| ParseDurationError::new(src, "duration overflows"))?
    };

    let int_nanos = int_val.checked_mul(unit_ns).ok_or_else(|| ParseDurationError::new(src, "duration overflows"))?;

    // 18 fractional digits suffice because `10^18 * 3600e9 = 3.6e30 < u128::MAX` and any further
    // digit contributes less than 10^-5 ns even for hours.
    let frac_nanos = if frac_str.is_empty() {
        0
    } else {
        let take = frac_str.len().min(18);
        let frac_val: u128 =
            frac_str[..take].parse::<u128>().map_err(|_| ParseDurationError::new(src, "invalid number"))?;
        let denom = 10_u128.pow(take as u32);
        (frac_val * unit_ns + denom / 2) / denom
    };

    let total_nanos = int_nanos
        .checked_add(frac_nanos)
        .ok_or_else(|| ParseDurationError::new(src, "duration overflows"))?;

    let secs =
        u64::try_from(total_nanos / NANOS_PER_SEC).map_err(|_| ParseDurationError::new(src, "duration overflows"))?;
    let subsec_nanos = (total_nanos % NANOS_PER_SEC) as u32;

    Ok(Duration::new(secs, subsec_nanos))
}

/// Format a [`Duration`] as an exact, human-readable duration string that [`parse_duration`]
/// round-trips losslessly.
#[cfg(any(feature = "serde", test))]
pub(crate) fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let nanos = d.subsec_nanos();

    if secs == 0 && nanos == 0 {
        return "0s".to_string();
    }

    if nanos == 0 {
        if secs.is_multiple_of(3_600) {
            return format!("{}h", secs / 3_600);
        }
        if secs.is_multiple_of(60) {
            return format!("{}m", secs / 60);
        }
        return format!("{secs}s");
    }

    let total_nanos = u128::from(secs) * NANOS_PER_SEC + u128::from(nanos);
    if total_nanos.is_multiple_of(1_000_000) {
        return format!("{}ms", total_nanos / 1_000_000);
    }
    if total_nanos.is_multiple_of(1_000) {
        return format!("{}us", total_nanos / 1_000);
    }
    format!("{total_nanos}ns")
}

/// Serde support for `Option<Duration>` that serializes human-readable formats as duration
/// strings (such as `"5s"`, `"100ms"`) and accepts both duration strings and standard
/// [`Duration`] representations on deserialization.
#[cfg(feature = "serde")]
pub(crate) mod option_serde {
    use std::fmt;
    use std::time::Duration;

    use serde::Deserialize;
    use serde::Deserializer;
    use serde::Serializer;
    use serde::de;
    use serde::de::MapAccess;
    use serde::de::SeqAccess;
    use serde::de::Visitor;

    use super::format_duration;
    use super::parse_duration;

    pub(crate) fn serialize<S>(value: &Option<Duration>, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        match value {
            None => serializer.serialize_none(),
            Some(d) if serializer.is_human_readable() => serializer.serialize_some(&format_duration(*d)),
            Some(d) => serializer.serialize_some(d),
        }
    }

    pub(crate) fn deserialize<'de, D>(deserializer: D) -> Result<Option<Duration>, D::Error>
    where D: Deserializer<'de> {
        if !deserializer.is_human_readable() {
            return Option::<Duration>::deserialize(deserializer);
        }

        struct OptionDurationVisitor;

        impl<'de> Visitor<'de> for OptionDurationVisitor {
            type Value = Option<Duration>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("null, a duration string like \"5s\" or \"100 ms\", or a Duration object")
            }

            fn visit_none<E>(self) -> Result<Self::Value, E>
            where E: de::Error {
                Ok(None)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E>
            where E: de::Error {
                Ok(None)
            }

            fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
            where D: Deserializer<'de> {
                deserializer.deserialize_any(DurationVisitor).map(Some)
            }
        }

        struct DurationVisitor;

        impl<'de> Visitor<'de> for DurationVisitor {
            type Value = Duration;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a duration string like \"5s\" or \"100 ms\", or a Duration object")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where E: de::Error {
                parse_duration(v).map_err(de::Error::custom)
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where A: MapAccess<'de> {
                Duration::deserialize(de::value::MapAccessDeserializer::new(map))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where A: SeqAccess<'de> {
                Duration::deserialize(de::value::SeqAccessDeserializer::new(seq))
            }
        }

        deserializer.deserialize_option(OptionDurationVisitor)
    }
}

#[cfg(test)]
mod duration_prop_test;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::format_duration;
    use super::parse_duration;

    #[test]
    fn test_parse_duration_valid() {
        let cases = [
            ("0ns", Duration::ZERO),
            ("0 s", Duration::ZERO),
            ("10ns", Duration::from_nanos(10)),
            ("250us", Duration::from_micros(250)),
            ("250 us", Duration::from_micros(250)),
            ("250µs", Duration::from_micros(250)),
            ("250 µs", Duration::from_micros(250)),
            ("100ms", Duration::from_millis(100)),
            ("100 ms", Duration::from_millis(100)),
            ("  100  ms  ", Duration::from_millis(100)),
            ("0.25ms", Duration::from_micros(250)),
            ("5s", Duration::from_secs(5)),
            ("5 s", Duration::from_secs(5)),
            ("1.5s", Duration::from_millis(1500)),
            (".5s", Duration::from_millis(500)),
            ("0.5m", Duration::from_secs(30)),
            ("2m", Duration::from_secs(120)),
            ("0.25h", Duration::from_secs(900)),
            ("1h", Duration::from_secs(3600)),
            ("18446744073709551615.999999999s", Duration::MAX),
        ];

        for (input, expected) in cases {
            assert_eq!(Ok(expected), parse_duration(input), "input={input:?}");
        }
    }

    #[test]
    fn test_parse_duration_invalid() {
        let cases = [
            "",
            "   ",
            "100",
            "ms",
            ".ms",
            "-5s",
            "+5s",
            "1.2.3s",
            "5d",
            "5sec",
            "100 ms extra",
            "18446744073709551616s",
            "18446744073709551615.9999999999s",
        ];

        for input in cases {
            assert!(parse_duration(input).is_err(), "expected error for input={input:?}");
        }
    }

    #[test]
    fn test_format_duration_round_trips() {
        let cases = [
            (Duration::ZERO, "0s"),
            (Duration::from_nanos(7), "7ns"),
            (Duration::from_micros(250), "250us"),
            (Duration::from_millis(100), "100ms"),
            (Duration::from_millis(1500), "1500ms"),
            (Duration::from_secs(5), "5s"),
            (Duration::from_secs(120), "2m"),
            (Duration::from_secs(3600), "1h"),
            (Duration::MAX, "18446744073709551615999999999ns"),
        ];

        for (d, expected) in cases {
            let formatted = format_duration(d);
            assert_eq!(expected, formatted, "d={d:?}");
            assert_eq!(Ok(d), parse_duration(&formatted), "formatted={formatted:?}");
        }
    }
}
