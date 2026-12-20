//! [`poll_until()`]: wait for a condition that no metric shows.

use std::future::Future;
use std::time::Duration;

use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

/// Checks `condition` every `interval` until it holds, and fails once `timeout` has passed
/// without it.
///
/// Use it for a condition that no metric shows, such as a counter of a test store or the reply of
/// an API call. Wait on metrics with `Raft::wait()` otherwise.
pub async fn poll_until<F, Fut>(
    interval: Duration,
    timeout: Duration,
    what: &str,
    mut condition: F,
) -> anyhow::Result<()>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = TypeConfig::now() + timeout;
    loop {
        if condition().await {
            return Ok(());
        }
        if TypeConfig::now() >= deadline {
            anyhow::bail!("timed out after {timeout:?} waiting for {what}");
        }
        TypeConfig::sleep(interval).await;
    }
}
