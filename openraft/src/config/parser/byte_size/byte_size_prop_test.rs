//! Tests of [`parse_size()`] against `parse-size` 1.1.0, the crate whose grammar it copies: for
//! random inputs, and for each number built from pieces at the parser's boundaries, it returns what
//! that crate returns, unless the crate overflows. It also reads back a size written in any unit,
//! and [`Config::build()`] reads `--snapshot-max-chunk-size` with it.

use std::collections::BTreeSet;

use proptest::arbitrary::any;
use proptest::bool;
use proptest::collection::vec;
use proptest::option;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::sample::Index;
use proptest::sample::select;
use proptest::strategy::Just;
use proptest::strategy::Strategy;

use super::parse_size;
use crate::Config;

/// The characters of the grammar, the letters in both cases, and two that it does not accept.
const GRAMMAR_CHARS: &str = "0123456789_ .eE+-kKmMgGtTpPiIbBxz";

/// Units in the grammar, each with its factor.
const UNITS: &[(&str, u64)] = &[
    ("", 1),
    ("B", 1),
    ("k", 1_000),
    ("MB", 1_000_000),
    ("g", 1_000_000_000),
    ("TB", 1_000_000_000_000),
    ("p", 1_000_000_000_000_000),
    ("EB", 1_000_000_000_000_000_000),
    ("KiB", 1 << 10),
    ("mi", 1 << 20),
    ("GiB", 1 << 30),
    ("Ti", 1 << 40),
    ("PIB", 1 << 50),
    ("eib", 1 << 60),
];

/// How the integer part of a written size is laid out.
#[derive(Debug, Clone, Copy)]
enum Layout {
    /// `1234567`
    Plain,
    /// `1_234_567` or `1 234 567`
    Grouped(char),
    /// `0001234567`
    LeadingZeros,
    /// `1.234567e6`: the decimal point after the first digit, and an exponent.
    Scientific,
}

/// The digits of a number: none, a few, those of a `u64` next to `u64::MAX`, or to `isize::MAX` on
/// a 64-bit target, followed by up to three more, or many.
fn digits() -> impl Strategy<Value = String> {
    let boundary = prop_oneof![
        Just(u64::MAX),
        (u64::MAX - 20)..=u64::MAX,
        (u64::MAX / 2 - 2)..=(u64::MAX / 2 + 2),
    ];
    prop_oneof![
        1 => Just(String::new()),
        3 => "[0-9]{1,4}",
        3 => (boundary, "[0-9]{0,3}").prop_map(|(n, more)| format!("{n}{more}")),
        2 => "[0-9]{17,45}",
    ]
}

/// An exponent: a marker, an optional sign, and a few digits, or digits next to where the size
/// rounds to 0 or overflows, or where the exponent overflows `i32`.
fn exponent() -> impl Strategy<Value = String> {
    let marker = select(vec!["e", "E", "e+", "e-", "E-"]);
    let boundary = [
        "18",
        "19",
        "20",
        "37",
        "38",
        "39",
        "2147483647",
        "2147483648",
        "99999999999",
    ];
    let digits = prop_oneof!["[0-9]{1,2}", select(boundary.to_vec()).prop_map(String::from)];
    (marker, digits).prop_map(|(marker, digits)| format!("{marker}{digits}"))
}

/// A number: digits, an optional decimal point among them, an optional exponent, and up to three
/// `_` or space separators anywhere.
fn number() -> impl Strategy<Value = String> {
    let point = option::of(any::<Index>());
    let separators = vec((any::<Index>(), select(vec!['_', ' '])), 0..=3);
    (digits(), point, option::of(exponent()), separators).prop_map(|(digits, point, exponent, separators)| {
        let mut number = digits;
        if let Some(point) = point {
            number.insert(point.index(number.len() + 1), '.');
        }
        number.extend(exponent);
        for (at, separator) in separators {
            number.insert(at.index(number.len() + 1), separator);
        }
        number
    })
}

/// A unit after an optional space: an optional prefix, `i` and `B`, each in either case.
fn unit() -> impl Strategy<Value = String> {
    let prefix = option::of(select("kKmMgGtTpPeE".chars().collect::<Vec<_>>()));
    let binary = option::of(select(vec!['i', 'I']));
    let byte = option::of(select(vec!['b', 'B']));
    (bool::ANY, prefix, binary, byte).prop_map(|(space, prefix, binary, byte)| {
        let space = space.then_some(' ');
        [space, prefix, binary, byte].into_iter().flatten().collect()
    })
}

/// An input: a number and a unit, a string of the grammar's characters, or any string.
fn input() -> impl Strategy<Value = String> {
    let chars = vec(select(GRAMMAR_CHARS.chars().collect::<Vec<_>>()), 0..24).prop_map(String::from_iter);
    prop_oneof![
        4 => (number(), unit()).prop_map(|(number, unit)| number + &unit),
        2 => chars,
        1 => any::<String>(),
    ]
}

/// Returns whether `parse-size` 1.1.0 may overflow on `src`.
///
/// That crate rounds a mantissa that does not fit `u64` by adding 1 to it, which overflows when the
/// mantissa is `u64::MAX` and the next digit is 5 or more: a debug build panics, and a release
/// build wraps to 0. This takes the digits of `u64::MAX` in a row, apart from separators and the
/// decimal point, and then a digit from 5 to 9.
fn overflows_parse_size(src: &str) -> bool {
    let digits = src.replace(['_', ' ', '.'], "");
    let max = u64::MAX.to_string();
    digits
        .match_indices(&max)
        .any(|(at, _)| matches!(digits.as_bytes().get(at + max.len()), Some(b'5'..=b'9')))
}

/// Writes `size` in `unit`, whose factor is `factor`, and returns the string with the size that it
/// stands for.
///
/// The integer part is `size / factor`. A decimal unit also writes the remainder as a fraction,
/// without trailing zeros, and a binary one drops it.
fn write_size(size: u64, (unit, factor): (&str, u64), layout: Layout) -> (String, u64) {
    let int = (size / factor).to_string();
    let rem = size % factor;

    let digits = factor.ilog10();
    let (frac, written) = if 10_u64.pow(digits) == factor {
        let frac = format!("{rem:0width$}", width = digits as usize);
        (frac.trim_end_matches('0').to_string(), size)
    } else {
        (String::new(), size - rem)
    };

    let point = if frac.is_empty() { "" } else { "." };
    let number = match layout {
        Layout::Plain => format!("{int}{point}{frac}"),
        Layout::Grouped(separator) => {
            let groups = int.as_bytes().rchunks(3).rev().map(String::from_utf8_lossy).collect::<Vec<_>>();
            format!("{}{point}{frac}", groups.join(&separator.to_string()))
        }
        Layout::LeadingZeros => format!("000{int}{point}{frac}"),
        Layout::Scientific => {
            let (first, rest) = int.split_at(1);
            format!("{first}.{rest}{frac}e{}", int.len() - 1)
        }
    };
    (number + unit, written)
}

/// A size next to 0, any size, or one next to `u64::MAX`.
fn size() -> impl Strategy<Value = u64> {
    prop_oneof![0u64..=1000, any::<u64>(), (u64::MAX - 1000)..=u64::MAX]
}

/// Any layout, grouped with `_` or a space.
fn layout() -> impl Strategy<Value = Layout> {
    prop_oneof![
        Just(Layout::Plain),
        select(vec!['_', ' ']).prop_map(Layout::Grouped),
        Just(Layout::LeadingZeros),
        Just(Layout::Scientific),
    ]
}

proptest! {
    /// `parse_size()` never panics, and returns what `parse-size` 1.1.0 returns, an error with the
    /// same message included, wherever that crate does not overflow.
    #[test]
    fn prop_parse_size_agrees_with_parse_size_1_1_0(src in input()) {
        let got = parse_size(&src).map_err(|e| e.to_string());
        if !overflows_parse_size(&src) {
            let want = ::parse_size::parse_size(&src).map_err(|e| e.to_string());
            prop_assert_eq!(got, want, "input: {:?}", src);
        }
    }

    /// A size written in any unit, with its integer part grouped, padded with zeros, or in
    /// scientific notation, parses back to the size it stands for.
    #[test]
    fn prop_parse_size_reads_written_sizes(size in size(), unit in select(UNITS), layout in layout()) {
        let (src, written) = write_size(size, unit, layout);
        prop_assert_eq!(parse_size(&src), Ok(written), "input: {:?}", src);
    }

    /// `Config::build()` reads `--snapshot-max-chunk-size` with `parse_size()`, and accepts a size
    /// from 1 to `isize::MAX`.
    #[test]
    fn prop_build_reads_the_snapshot_chunk_size(src in input()) {
        let arg = format!("--snapshot-max-chunk-size={src}");
        let got = Config::build(&["foo", &arg]).map(|config| config.snapshot_max_chunk_size);

        let max = u64::try_from(isize::MAX).unwrap_or(u64::MAX);
        let want = parse_size(&src).ok().filter(|size| (1..=max).contains(size));
        prop_assert_eq!(got.ok(), want, "input: {:?}", src);
    }
}

/// `parse_size()` returns what `parse-size` 1.1.0 returns for every number built from pieces at
/// the parser's boundaries, which random inputs rarely combine: a mantissa next to `u64::MAX`, then
/// digits that round it up or do not, with the decimal point before them or before the mantissa's
/// last digit; an exponent next to where `10^e` overflows, where a size rounds to 0, or where the
/// exponent overflows `i32`; and a unit next to the largest.
#[test]
fn test_parse_size_agrees_with_parse_size_1_1_0_at_boundaries() {
    let mantissas = [
        "",
        "0",
        "1",
        "5",
        "1844674407370955161",
        "18446744073709551614",
        "18446744073709551615",
        "18446744073709551616",
    ];
    let tails = ["", "4", "5", "6", "49", "50", "99"];
    let exponents = [
        "",
        "e0",
        "e1",
        "e-1",
        "e18",
        "e19",
        "e20",
        "e-18",
        "e-19",
        "e-20",
        "e-36",
        "e-37",
        "e-38",
        "e-39",
        "e+2147483647",
        "e2147483648",
        "e-2147483648",
        "e-2147483649",
        "e-99999999999",
    ];
    let units = ["", "B", "k", "Ki", "P", "E", "EiB"];

    let mut numbers = BTreeSet::new();
    for mantissa in mantissas {
        for tail in tails {
            // No point, one before the tail, one before the mantissa's last digit, and one first.
            for point in [None, Some(mantissa.len()), mantissa.len().checked_sub(1), Some(0)] {
                let mut number = format!("{mantissa}{tail}");
                if let Some(at) = point {
                    number.insert(at, '.');
                }
                numbers.insert(number);
            }
        }
    }

    for number in &numbers {
        for exponent in exponents {
            for unit in units {
                let src = format!("{number}{exponent}{unit}");
                if overflows_parse_size(&src) {
                    continue;
                }
                let got = parse_size(&src).map_err(|e| e.to_string());
                let want = ::parse_size::parse_size(&src).map_err(|e| e.to_string());
                assert_eq!(got, want, "input: {src:?}");
            }
        }
    }
}
