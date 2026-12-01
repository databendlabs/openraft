//! A tracing log for comparing simulation runs, written when `OPENRAFT_SIM_LOG` names a file.
//!
//! A regular log is stamped with the wall clock and the thread id, so no two runs match. While
//! [`block_on`](crate::SimRuntime) runs, this module routes the events of its thread to a file
//! instead, through a thread-local default subscriber: each event is stamped with virtual time,
//! thread and span ids are left out, and the wall-clock rendering of instants is masked
//! (`DisplayInstant` converts through `SystemTime::now()`).
//!
//! The level comes from `RUST_LOG`, and defaults to `DEBUG`. Every runtime in the process appends
//! to the same file, which is truncated when the first one starts. Concurrent tests can interleave
//! events in different orders even with the same seed. For byte-for-byte comparisons, keep the
//! seed and log settings fixed and run tests serially (`--test-threads=1`), or run each test in its
//! own process with a distinct `OPENRAFT_SIM_LOG` path.

use std::fmt::Write as _;
use std::fs::File;
use std::sync::Mutex;
use std::sync::OnceLock;

use tracing::Dispatch;
use tracing::Event;
use tracing::Subscriber;
use tracing::dispatcher::DefaultGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::Registry;
use tracing_subscriber::fmt;
use tracing_subscriber::fmt::FmtContext;
use tracing_subscriber::fmt::FormatEvent;
use tracing_subscriber::fmt::FormatFields;
use tracing_subscriber::fmt::FormattedFields;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;

use crate::SimInstant;

/// Names the file the reproducible log is written to. Unset, nothing is installed.
pub const SIM_LOG_ENV: &str = "OPENRAFT_SIM_LOG";

/// Makes the reproducible log the default subscriber of this thread until the guard drops.
/// Returns `None` when [`SIM_LOG_ENV`] is unset.
pub(crate) fn enter() -> Option<DefaultGuard> {
    static DISPATCH: OnceLock<Option<Dispatch>> = OnceLock::new();

    let dispatch = DISPATCH.get_or_init(|| {
        let path = std::env::var_os(SIM_LOG_ENV)?;
        let file = File::create(&path).unwrap_or_else(|e| panic!("{SIM_LOG_ENV}={path:?}: {e}"));
        let directives = std::env::var(EnvFilter::DEFAULT_ENV).unwrap_or_else(|_| "DEBUG".to_string());
        let layer = fmt::Layer::new().with_writer(Mutex::new(file)).with_ansi(false).event_format(SimEventFormatter);
        Some(Dispatch::new(
            Registry::default().with(EnvFilter::new(directives)).with(layer),
        ))
    });
    dispatch.as_ref().map(tracing::dispatcher::set_default)
}

struct SimEventFormatter;

impl<S, N> FormatEvent<S, N> for SimEventFormatter
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'writer> FormatFields<'writer> + 'static,
{
    fn format_event(&self, ctx: &FmtContext<'_, S, N>, mut writer: Writer<'_>, event: &Event<'_>) -> std::fmt::Result {
        let mut line = String::new();

        match SimInstant::try_now() {
            Some(now) => {
                let elapsed = now.elapsed_since_start();
                write!(line, "{}.{:09}", elapsed.as_secs(), elapsed.subsec_nanos())?;
            }
            None => line.push('-'),
        }
        write!(line, " {:>5} ", event.metadata().level().as_str())?;

        if let Some(scope) = ctx.event_scope() {
            for span in scope.from_root() {
                write!(line, "{}@{}", span.metadata().target(), span.metadata().name())?;
                let ext = span.extensions();
                if let Some(fields) = &ext.get::<FormattedFields<N>>()
                    && !fields.is_empty()
                {
                    write!(line, "{{{}}}", fields)?;
                }
                line.push_str(": ");
            }
        }

        ctx.format_fields(Writer::new(&mut line), event)?;
        writeln!(writer, "{}", mask_wall_clock(&line))
    }
}

/// Replaces the two formats `DisplayInstant` renders a wall-clock time in: `HH:MM:SS.ffffff` and
/// `yyyy-mm-ddTHH:MM:SS.ffffffZ`.
///
/// Openraft 0.10.0 and earlier append a UTC offset to the full format, as in `...Z+0800`. This
/// crate also runs with those releases, so the offset is masked as well.
fn mask_wall_clock(line: &str) -> String {
    // '9' stands for a digit and 'S' for a sign; every other byte must match literally. A pattern
    // that extends another comes first, so that the longest match wins.
    const PATTERNS: &[&[u8]] = &[
        b"9999-99-99T99:99:99.999999ZS9999",
        b"9999-99-99T99:99:99.999999Z",
        b"99:99:99.999999",
    ];

    fn matches_at(bytes: &[u8], at: usize, pattern: &[u8]) -> bool {
        bytes.len() >= at + pattern.len()
            && pattern.iter().zip(&bytes[at..]).all(|(p, b)| match p {
                b'9' => b.is_ascii_digit(),
                b'S' => *b == b'+' || *b == b'-',
                _ => p == b,
            })
    }

    let bytes = line.as_bytes();
    let mut masked = String::with_capacity(line.len());
    let mut copied_to = 0;
    let mut at = 0;
    while at < bytes.len() {
        let Some(pattern) = PATTERNS.iter().find(|p| matches_at(bytes, at, p)) else {
            at += 1;
            continue;
        };
        masked.push_str(&line[copied_to..at]);
        masked.push_str("<wall-clock>");
        at += pattern.len();
        copied_to = at;
    }
    masked.push_str(&line[copied_to..]);
    masked
}

#[cfg(test)]
mod tests {
    use super::mask_wall_clock;

    #[test]
    fn masks_both_instant_formats() {
        assert_eq!(
            mask_wall_clock("sent at 08:12:33.123456, lease 2026-09-14T08:12:33.123456Z ok"),
            "sent at <wall-clock>, lease <wall-clock> ok"
        );
        assert_eq!(
            mask_wall_clock("0.000006000 DEBUG no instants: 12:3"),
            "0.000006000 DEBUG no instants: 12:3"
        );
    }

    #[test]
    fn full_instants_on_different_dates_mask_alike() {
        let a = mask_wall_clock("lease 2026-09-14T08:12:33.123456Z ok");
        let b = mask_wall_clock("lease 2027-01-02T23:59:59.000001Z ok");
        assert_eq!(a, "lease <wall-clock> ok");
        assert_eq!(a, b);
    }

    #[test]
    fn masks_the_utc_offset_of_old_full_instants() {
        assert_eq!(
            mask_wall_clock("lease 2026-09-14T08:12:33.123456Z+0300, until 2026-09-14T08:12:34.000000Z-0500."),
            "lease <wall-clock>, until <wall-clock>."
        );
        assert_eq!(
            mask_wall_clock("2026-09-14T08:12:33.123456Z+03 2026-09-14T08:12:33.123456Z-x"),
            "<wall-clock>+03 <wall-clock>-x"
        );
    }

    #[test]
    fn keeps_the_text_around_masked_instants() {
        assert_eq!(
            mask_wall_clock("é08:12:33.123456ü2026-09-14T08:12:33.123456Zß08:12:33.1234"),
            "é<wall-clock>ü<wall-clock>ß08:12:33.1234"
        );
    }
}
