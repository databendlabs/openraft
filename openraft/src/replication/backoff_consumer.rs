//! Consumer handle for the shared [`Backoff`](crate::network::Backoff) owned by
//! [`BackoffState`](crate::replication::backoff_state::BackoffState).
//!
//! The worker samples a delay before opening the stream, and the request stream samples
//! delays for later requests. Either clears the active iterator on reset. `BackoffState`
//! tracks the error rank and enables new iterators after RPC errors.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use rt::WatchReceiver;

use crate::RaftTypeConfig;
use crate::async_runtime::Select3;
use crate::errors::ReplicationClosed;
use crate::replication::backoff_state::ActiveBackoff;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::WatchReceiverOf;

/// Handle for sampling delays and waking on reset or successful-response clear.
///
/// Shares the iterator with
/// [`BackoffState`](crate::replication::backoff_state::BackoffState), which controls when a new
/// iterator is enabled. Constructed by
/// [`BackoffState::consumer`](crate::replication::backoff_state::BackoffState::consumer).
#[derive(Clone)]
pub(crate) struct BackoffConsumer<C>
where C: RaftTypeConfig
{
    pub(crate) inner: Arc<Mutex<Option<ActiveBackoff>>>,

    /// Backoff is reset (externally or by
    /// [`BackoffState::on_success`](crate::replication::backoff_state::BackoffState::on_success))
    /// and the sleep should be aborted.
    pub(crate) reset_rx: WatchReceiverOf<C, ()>,

    /// RaftCore drops the sender to stop replication.
    pub(crate) cancel_rx: WatchReceiverOf<C, ()>,
}

impl<C> BackoffConsumer<C>
where C: RaftTypeConfig
{
    /// Returns the pending delay or samples the next one, or `None` if backoff is not enabled.
    ///
    /// The sampled delay stays pending until its sleep completes, so a canceled wait does not
    /// skip a step of the backoff sequence.
    pub(crate) fn next_delay(&self) -> Option<Duration> {
        let mut guard = self.inner.lock().unwrap();
        let active = guard.as_mut()?;
        Some(active.next_or_pending())
    }

    /// Returns `Ok(false)` if no backoff is active. Otherwise waits and returns `Ok(true)`
    /// after the delay, an explicit reset, or a successful-response clear, or `Err` if
    /// replication is canceled first.
    ///
    /// `reset_rx` is signaled both by external resets and by
    /// [`BackoffState::on_success`](crate::replication::backoff_state::BackoffState::on_success).
    /// Waking on success handles pipelined transports: after `ReplicationCore` waits out one
    /// setup delay and opens `stream_append`, batch 1 is yielded immediately, and the transport
    /// polls batch 2 before batch 1's response arrives. Because backoff is still active until
    /// that response is observed, batch 2 enters this wait; signaling `reset_rx` lets
    /// `on_success()` release batch 2 immediately once batch 1 succeeds instead of sleeping the
    /// full backoff interval.
    ///
    /// A reset drops the iterator, so later requests are not delayed until `BackoffState`
    /// enables a new one.
    pub(crate) async fn backoff_if_enabled(&mut self) -> Result<bool, ReplicationClosed> {
        let Some(sleep_duration) = self.next_delay() else {
            return Ok(false);
        };

        let sleep = C::sleep(sleep_duration);
        let cancel = self.cancel_rx.changed();
        let reset = self.reset_rx.changed();

        tracing::debug!("backoff timeout: {:?}", sleep_duration);

        let selected = C::select3(cancel, reset, sleep).await;
        match selected {
            Select3::Third(_) => {
                tracing::debug!("backoff timeout");
                if let Some(active) = self.inner.lock().unwrap().as_mut() {
                    active.complete_pending();
                }
            }
            Select3::First(cancel_res) => {
                tracing::info!(
                    "Replication Stream is canceled, res: {:?}, when:(backoff_if_enabled:wait-for-changed)",
                    cancel_res
                );
                return Err(ReplicationClosed::new("canceled during backoff"));
            }
            Select3::Second(reset_res) => {
                tracing::info!(
                    "Backoff is reset, res: {:?}, when:(backoff_if_enabled:wait-for-changed)",
                    reset_res
                );
                // once reset is received, clear the backoff state.
                self.inner.lock().unwrap().take();
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::time::Duration;

    use futures_util::FutureExt;
    use rt::WatchSender;

    use crate::engine::testing::UTConfig;
    use crate::network::Backoff;
    use crate::replication::backoff_state::BackoffState;
    use crate::type_config::TypeConfigExt;

    fn constant_200ms_backoff() -> Backoff {
        Backoff::new(std::iter::repeat(Duration::from_millis(200)))
    }

    /// The consumer yields a delay only while backoff is enabled on the owning
    /// `BackoffState`, and returns `None` once the state clears it.
    #[test]
    fn samples_delay_only_when_enabled() {
        let (reset_tx, reset_rx) = UTConfig::<()>::watch_channel(());
        let (_cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
        let mut state = BackoffState::<UTConfig>::new(Arc::new(Mutex::new(reset_tx)));
        let consumer = state.consumer(reset_rx, cancel_rx);

        assert_eq!(consumer.next_delay(), None, "disabled: no delay");

        state.on_error(100);
        state.reconcile(constant_200ms_backoff);

        assert_eq!(
            consumer.next_delay(),
            Some(Duration::from_millis(200)),
            "enabled: yields configured delay"
        );

        state.on_success();

        assert_eq!(consumer.next_delay(), None, "after success: no delay");
    }

    /// A reset during an active wait stops the delay and clears the iterator.
    #[test]
    fn reset_interrupts_active_backoff() {
        UTConfig::<()>::run(async {
            let (reset_tx, reset_rx) = UTConfig::<()>::watch_channel(());
            let reset_tx = Arc::new(Mutex::new(reset_tx));
            let (_cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
            let mut state = BackoffState::<UTConfig>::new(reset_tx.clone());
            let mut consumer = state.consumer(reset_rx, cancel_rx);

            state.on_error(100);
            state.reconcile(constant_200ms_backoff);

            let wait = consumer.backoff_if_enabled();
            let mut wait = Box::pin(wait);
            let pending = wait.as_mut().now_or_never();
            assert!(pending.is_none(), "backoff should wait before reset");

            reset_tx.lock().unwrap().send(()).unwrap();
            let result = UTConfig::<()>::timeout(Duration::from_millis(100), wait).await;
            assert!(result.expect("reset should interrupt the 200ms wait").unwrap());

            let next_delay = consumer.next_delay();
            assert_eq!(next_delay, None);
        });
    }

    /// Clearing backoff via `BackoffState::on_success()` wakes an active wait immediately,
    /// so a pipelined request waiting behind an in-flight request does not sleep the full interval.
    #[test]
    fn on_success_interrupts_active_backoff() {
        UTConfig::<()>::run(async {
            let (reset_tx, reset_rx) = UTConfig::<()>::watch_channel(());
            let (_cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
            let mut state = BackoffState::<UTConfig>::new(Arc::new(Mutex::new(reset_tx)));
            let mut consumer = state.consumer(reset_rx, cancel_rx);

            state.on_error(100);
            state.reconcile(|| Backoff::new(std::iter::repeat(Duration::from_secs(60))));

            let wait = consumer.backoff_if_enabled();
            let mut wait = Box::pin(wait);
            let pending = wait.as_mut().now_or_never();
            assert!(pending.is_none(), "backoff should wait before success");

            state.on_success();
            let result = UTConfig::<()>::timeout(Duration::from_millis(100), wait).await;
            assert!(result.expect("on_success should interrupt the 60s wait").unwrap());

            assert_eq!(consumer.next_delay(), None);
        });
    }

    /// Dropping a pending wait before it finishes preserves the sampled delay so the next wait
    /// does not skip an element of the backoff series.
    #[test]
    fn canceled_wait_preserves_sampled_delay() {
        UTConfig::<()>::run(async {
            let (reset_tx, reset_rx) = UTConfig::<()>::watch_channel(());
            let (_cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
            let mut state = BackoffState::<UTConfig>::new(Arc::new(Mutex::new(reset_tx)));
            let mut consumer = state.consumer(reset_rx, cancel_rx);

            state.on_error(100);
            state.reconcile(|| Backoff::new([Duration::from_millis(200), Duration::from_millis(400)].into_iter()));

            {
                let mut wait = std::pin::pin!(consumer.backoff_if_enabled());
                assert!(wait.as_mut().now_or_never().is_none());
            }

            assert_eq!(consumer.next_delay(), Some(Duration::from_millis(200)));
        });
    }
}
