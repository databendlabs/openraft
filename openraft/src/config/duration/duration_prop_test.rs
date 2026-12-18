//! Property tests of [`parse_duration()`]. It reads back a duration that [`format_duration()`]
//! writes, or one written as a decimal number of any unit, it never panics, and
//! [`Config::build()`] reads `--append-entries-timeout` with it.
//!
//! [`Config::build()`]: crate::Config::build

use std::time::Duration;

use proptest::arbitrary::any;
use proptest::bool;
use proptest::collection::vec;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::sample::select;
use proptest::strategy::Strategy;

use super::NANOS_PER_SEC;
use super::format_duration;
use super::parse_duration;

/// The nanoseconds in `Duration::MAX`.
const MAX_NANOS: u128 = Duration::MAX.as_nanos();

/// The units of the grammar, each with its length in nanoseconds.
const UNITS: &[(&str, u128)] = &[
    ("ns", 1),
    ("us", 1_000),
    ("µs", 1_000),
    ("ms", 1_000_000),
    ("s", NANOS_PER_SEC),
    ("m", 60 * NANOS_PER_SEC),
    ("h", 3_600 * NANOS_PER_SEC),
];

/// Tokens of the grammar, and some that it does not accept.
const TOKENS: &[&str] = &[
    "0",
    "1",
    "5",
    "9",
    "999999999",
    "18446744073709551615",
    ".",
    " ",
    "\t",
    "ns",
    "us",
    "µs",
    "ms",
    "s",
    "m",
    "h",
    "µ",
    "+",
    "-",
    "e",
    "d",
];

/// How a decimal duration is written.
#[derive(Debug, Clone)]
struct Layout {
    /// Zeros after the fraction digits that the value needs.
    extra_zeros: usize,

    /// Whether a zero integer part is left out before a fraction, as in `.5s`.
    bare_fraction: bool,

    /// Whitespace before the number, between it and the unit, and after the unit.
    spaces: [&'static str; 3],
}

/// A number of nanoseconds: next to 0, a whole number of a unit, any that fits a `u64`, any up to
/// `Duration::MAX`, or one next to `Duration::MAX`, on either side.
fn nanos() -> impl Strategy<Value = u128> {
    let unit = select(UNITS.iter().map(|(_, unit_nanos)| *unit_nanos).collect::<Vec<_>>());
    prop_oneof![
        0u128..=3,
        (unit, 0u128..=1_000_000).prop_map(|(unit_nanos, n)| unit_nanos * n),
        any::<u64>().prop_map(u128::from),
        0..=MAX_NANOS,
        (MAX_NANOS - 3)..=(MAX_NANOS + 3),
    ]
}

/// A duration from [`nanos()`].
fn duration() -> impl Strategy<Value = Duration> {
    nanos().prop_filter_map("longer than Duration::MAX", duration_of)
}

/// The duration of `nanos` nanoseconds, if a `Duration` holds it.
fn duration_of(nanos: u128) -> Option<Duration> {
    let secs = u64::try_from(nanos / NANOS_PER_SEC).ok()?;
    let subsec_nanos = u32::try_from(nanos % NANOS_PER_SEC).ok()?;
    Some(Duration::new(secs, subsec_nanos))
}

/// Any layout: up to three extra zeros, with or without the zero integer part, and no space, a
/// space, a tab or an ideographic space at each of the three places.
fn layout() -> impl Strategy<Value = Layout> {
    let space = || select(vec!["", " ", "\t", "\u{3000}"]);
    (0usize..=3, bool::ANY, [space(), space(), space()]).prop_map(|(extra_zeros, bare_fraction, spaces)| Layout {
        extra_zeros,
        bare_fraction,
        spaces,
    })
}

/// Writes `nanos` as a decimal number of `unit`, which is `unit_nanos` long, laid out as `layout`
/// says.
///
/// The fraction has the digits that the value needs, at most `k` for a unit of `10^k` nanoseconds.
/// The fraction of a minute or an hour may not end, so it gets 18 digits, rounded down. They are
/// less than `3.6e-6` ns below the value, so the parsed duration rounds back to it.
fn write_decimal(nanos: u128, (unit, unit_nanos): (&str, u128), layout: &Layout) -> String {
    let int = nanos / unit_nanos;
    let rem = nanos % unit_nanos;

    let frac = format!("{:018}", rem * 10_u128.pow(18) / unit_nanos);
    let mut frac = frac.trim_end_matches('0').to_string();
    frac.extend(std::iter::repeat_n('0', layout.extra_zeros));

    let number = match (int, frac.is_empty()) {
        (_, true) => int.to_string(),
        (0, false) if layout.bare_fraction => format!(".{frac}"),
        (_, false) => format!("{int}.{frac}"),
    };
    let [before, between, after] = layout.spaces;
    format!("{before}{number}{between}{unit}{after}")
}

/// An input: a decimal duration, a string of the grammar's tokens, or any string.
fn input() -> impl Strategy<Value = String> {
    let decimal =
        (nanos(), select(UNITS), layout()).prop_map(|(nanos, unit, layout)| write_decimal(nanos, unit, &layout));
    let tokens = vec(select(TOKENS), 0..8).prop_map(|tokens| tokens.concat());
    prop_oneof![2 => decimal, 2 => tokens, 1 => any::<String>()]
}

proptest! {
    /// `parse_duration()` reads the string that `format_duration()` writes back to the same
    /// duration.
    #[test]
    fn prop_parse_duration_reads_formatted_durations(d in duration()) {
        let src = format_duration(d);
        prop_assert_eq!(parse_duration(&src), Ok(d), "input: {:?}", src);
    }

    /// A duration written as a decimal number of any unit, with or without whitespace around the
    /// number and the unit, parses back to the same duration, and one longer than `Duration::MAX`
    /// fails.
    #[test]
    fn prop_parse_duration_reads_decimal_durations(nanos in nanos(), unit in select(UNITS), layout in layout()) {
        let src = write_decimal(nanos, unit, &layout);
        prop_assert_eq!(parse_duration(&src).ok(), duration_of(nanos), "input: {:?}", src);
    }

    /// For any string, `parse_duration()` returns a duration or an error, without a panic.
    #[test]
    fn prop_parse_duration_never_panics(src in input()) {
        let _ = parse_duration(&src);
    }

    /// For any string, `Config::build()` reads `--append-entries-timeout` with `parse_duration()`,
    /// and accepts any duration but zero.
    #[cfg(feature = "clap")]
    #[test]
    fn prop_build_reads_the_append_entries_timeout(src in input()) {
        let arg = format!("--append-entries-timeout={src}");
        let got = crate::Config::build(&["foo", &arg]).map(|config| config.append_entries_timeout);

        let want = parse_duration(&src).ok().filter(|d| !d.is_zero());
        prop_assert_eq!(got.ok(), want.map(Some), "input: {:?}", src);
    }
}
