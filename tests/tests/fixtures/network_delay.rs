use std::env;
use std::time::Duration;

use openraft::AsyncRuntime;
use openraft::RaftTypeConfig;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::AsyncRuntimeOf;
use rand::RngExt;

const NETWORK_SEND_DELAY_ENV: &str = "OPENRAFT_NETWORK_SEND_DELAY";

fn delay_from_env(raw: Result<String, env::VarError>, fallback_ms: u64) -> u64 {
    let raw = match raw {
        Ok(raw) => raw,
        Err(env::VarError::NotPresent) => return fallback_ms,
        Err(err) => panic!("cannot read {NETWORK_SEND_DELAY_ENV}: {err}"),
    };
    let delay_ms = raw.parse::<u64>().unwrap_or_else(|err| {
        panic!("invalid {NETWORK_SEND_DELAY_ENV}={raw:?}: expected a non-negative integer in milliseconds ({err})")
    });
    tracing::info!("{NETWORK_SEND_DELAY_ENV} set send-delay to {raw} ms");
    delay_ms
}

/// Read `OPENRAFT_NETWORK_SEND_DELAY`, or keep `fallback_ms` when it is absent.
///
/// Panics if the setting is present but cannot be read as a `u64`.
pub(super) fn configured_network_send_delay(fallback_ms: u64) -> u64 {
    delay_from_env(env::var(NETWORK_SEND_DELAY_ENV), fallback_ms)
}

/// Sleep for one send delay on `C`'s runtime.
///
/// A `delay_ms` of 0 returns immediately. A positive delay sleeps for a random
/// duration of at least 1 ms and at most `delay_ms`. The draw is
/// `random % delay_ms`, and that remainder can be 0. Sleeping for 0 ms makes an
/// observation of the delay flake, so the sleep adds 1 ms.
pub(super) async fn apply_send_delay<C>(delay_ms: u64)
where C: RaftTypeConfig {
    if delay_ms == 0 {
        return;
    }

    let random = AsyncRuntimeOf::<C>::thread_rng().random::<u64>();
    let offset = random % delay_ms;
    let sleep_ms = offset + 1;
    let timeout = Duration::from_millis(sleep_ms);
    C::sleep(timeout).await;
}

#[cfg(test)]
mod tests {
    use std::env::VarError;

    use super::delay_from_env;

    /// `OPENRAFT_NETWORK_SEND_DELAY` keeps the caller default when absent and overrides it when
    /// set.
    #[test]
    fn delay_from_env_keeps_fallback_or_uses_decimal() {
        assert_eq!(15, delay_from_env(Err(VarError::NotPresent), 15));
        assert_eq!(0, delay_from_env(Ok("0".to_string()), 15));
        assert_eq!(40, delay_from_env(Ok("40".to_string()), 15));
    }

    #[test]
    #[should_panic(expected = "invalid OPENRAFT_NETWORK_SEND_DELAY=\"fast\"")]
    fn delay_from_env_reports_invalid_decimal() {
        delay_from_env(Ok("fast".to_string()), 15);
    }

    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "cannot read OPENRAFT_NETWORK_SEND_DELAY")]
    fn delay_from_env_reports_non_unicode() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        delay_from_env(Err(VarError::NotUnicode(OsString::from_vec(vec![0xff]))), 15);
    }
}
