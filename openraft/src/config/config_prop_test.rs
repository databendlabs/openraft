//! A property test of [`Config::validate()`]: a config that it accepts builds the engine's timers
//! and its backoff without a panic.

use std::ops::RangeInclusive;
use std::time::Duration;

use proptest::arbitrary::any;
use proptest::option;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::sample::select;
use proptest::strategy::Just;
use proptest::strategy::Strategy;

use crate::Config;
use crate::engine::EngineConfig;
use crate::engine::testing::UTConfig;
use crate::type_config::alias::AsyncRuntimeOf;

/// Backoff policies that parse, and some that do not.
const BACKOFFS: &[&str] = &[
    "200ms",
    "1ms 2ms 4ms ...1s",
    "1ms 2ms 3ms ...1500ms",
    "500ms 500ms 500ms",
    "100ms 90ms 70ms",
    "10ms 20ms ...2s",
    "0ns",
    "",
    "...1s",
    "1ms .. ..1s",
    "fast",
];

/// A setting next to a boundary that `validate()` checks it against.
#[derive(Debug, Clone, Copy)]
enum Near {
    /// The setting is unset.
    Unset,
    /// This value, wherever it falls.
    Value(u64),
    /// This far past the boundary, or before it when negative, within `u64`.
    Edge(i8),
}

impl Near {
    fn resolve(self, boundary: u128) -> Option<u64> {
        match self {
            Self::Unset => None,
            Self::Value(value) => Some(value),
            Self::Edge(offset) => {
                let value = i128::try_from(boundary).unwrap_or(i128::MAX).saturating_add(i128::from(offset));
                let value = value.clamp(0, i128::from(u64::MAX));
                Some(u64::try_from(value).unwrap_or(u64::MAX))
            }
        }
    }
}

/// A number of milliseconds: small, any, or next to `u64::MAX / 2` or `u64::MAX`.
fn millis() -> impl Strategy<Value = u64> {
    prop_oneof![
        0u64..=1000,
        any::<u64>(),
        (u64::MAX / 2 - 2)..=(u64::MAX / 2 + 2),
        (u64::MAX - 2)..=u64::MAX,
    ]
}

/// The gap from one setting to the next one up: mostly one or a few, sometimes none or any.
fn gap() -> impl Strategy<Value = u64> {
    prop_oneof![1 => Just(0u64), 3 => Just(1u64), 3 => 2u64..=1000, 2 => any::<u64>()]
}

/// A setting that is unset, any value, or within `offsets` of a boundary.
fn near(offsets: RangeInclusive<i8>) -> impl Strategy<Value = Near> {
    prop_oneof![
        2 => Just(Near::Unset),
        1 => any::<u64>().prop_map(Near::Value),
        2 => offsets.prop_map(Near::Edge),
    ]
}

/// The heartbeat interval and the election timeouts: most in increasing order, some of them next
/// to each other, and some in any order.
fn timeouts() -> impl Strategy<Value = (u64, u64, u64)> {
    let sorted = [millis(), millis(), millis()].prop_map(|mut timeouts| {
        timeouts.sort_unstable();
        (timeouts[0], timeouts[1], timeouts[2])
    });
    let chained = (millis(), gap(), gap()).prop_map(|(heartbeat, min_gap, max_gap)| {
        let min = heartbeat.saturating_add(min_gap);
        (heartbeat, min, min.saturating_add(max_gap))
    });
    prop_oneof![2 => sorted, 2 => chained, 1 => (millis(), millis(), millis())]
}

/// A config whose timers and backoff policy lie next to the boundaries that `validate()` checks.
fn config() -> impl Strategy<Value = Config> {
    let append_entries_timeout = option::of(prop_oneof![
        Just(Duration::ZERO),
        Just(Duration::from_nanos(1)),
        Just(Duration::MAX),
        any::<u64>().prop_map(Duration::from_millis),
    ]);
    let backoff = option::of(select(BACKOFFS).prop_map(String::from));

    // An `Edge` lies next to the boundary of its setting: `validate()` accepts a
    // `heartbeat_min_interval` below the room between the heartbeat interval and the minimum
    // election timeout, and a `quorum_loss_probe_interval` from twice the maximum on. Most offsets
    // fall on the accepted side.
    (timeouts(), near(-3..=0), near(-1..=2), append_entries_timeout, backoff).prop_map(
        |((heartbeat, min, max), heartbeat_min_interval, probe_interval, append_entries_timeout, backoff)| {
            let room = u128::from(min.saturating_sub(heartbeat));
            Config {
                heartbeat_interval: heartbeat,
                election_timeout_min: min,
                election_timeout_max: max,
                heartbeat_min_interval: heartbeat_min_interval.resolve(room),
                quorum_loss_probe_interval: probe_interval.resolve(u128::from(max) * 2),
                append_entries_timeout,
                backoff,
                ..Config::default()
            }
        },
    )
}

/// A config from [`config()`] that `validate()` accepts.
fn valid_config() -> impl Strategy<Value = Config> {
    config().prop_filter_map("rejected by validate()", |config| config.validate().ok())
}

proptest! {
    /// Every config that `validate()` accepts builds its engine config and its backoff without a
    /// panic. Each sampled election timeout lies from `election_timeout_min` up to, but not
    /// including, `election_timeout_max`. The leader lease lasts `election_timeout_max`, a node that
    /// sees a greater log waits twice that, and the backoff never ends.
    #[test]
    fn prop_a_valid_config_builds_its_timers_and_backoff(config in valid_config()) {
        let (min, max) = (config.election_timeout_min, config.election_timeout_max);
        let timeouts = u128::from(min)..u128::from(max);

        let mut engine_config = EngineConfig::<UTConfig>::new(0, &config);
        let timers = &engine_config.timer_config;
        prop_assert_eq!(timers.leader_lease, Duration::from_millis(max));
        prop_assert_eq!(timers.smaller_log_timeout.as_millis(), u128::from(max) * 2);
        prop_assert_eq!(
            engine_config.quorum_loss_probe_interval,
            config.quorum_loss_probe_interval.map(Duration::from_millis)
        );

        for _ in 0..4 {
            let sampled = engine_config.timer_config.election_timeout.as_millis();
            prop_assert!(timeouts.contains(&sampled), "sampled {} out of {:?}", sampled, timeouts);
            engine_config.resample_election_timeout();
        }
        let sampled = config.new_rand_election_timeout::<AsyncRuntimeOf<UTConfig>>();
        prop_assert!((min..max).contains(&sampled), "sampled {} out of {}..{}", sampled, min, max);

        let heartbeat = Duration::from_millis(config.heartbeat_interval);
        prop_assert_eq!(config.append_entries_timeout(), config.append_entries_timeout.unwrap_or(heartbeat));

        let delays = config.build_backoff().take(64).count();
        prop_assert_eq!(delays, 64);
    }
}
