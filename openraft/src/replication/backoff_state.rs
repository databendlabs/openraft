//! Backoff state for replication.
//!
//! Owns the two pieces of state that together decide whether a replication session
//! should throttle outgoing requests after transient RPC errors:
//!
//! - `rank`: accumulated error weight, reset on success.
//! - `inner`: the active [`Backoff`] iterator. Shared with the request-stream generator through a
//!   [`BackoffConsumer`], which samples delays and clears the iterator on an explicit reset.
//!
//! Both pieces must be cleared on success; otherwise a stale [`Backoff`] left over
//! from a prior error throttles every subsequent request in the same stream session
//! until the session ends (see
//! [issue #1723](https://github.com/databendlabs/openraft/issues/1723)).

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use rt::WatchSender;

use crate::RaftTypeConfig;
use crate::errors::RPCError;
use crate::network::Backoff;
use crate::replication::EXHAUSTED_BACKOFF_DELAY;
use crate::replication::backoff_consumer::BackoffConsumer;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::alias::WatchSenderOf;

/// Error-rank threshold above which backoff is enabled.
const BACKOFF_RANK_THRESHOLD: u64 = 20;

/// Active backoff iterator shared between [`BackoffState`] and [`BackoffConsumer`].
///
/// `pending` holds a delay sampled from `iter` whose sleep has not completed yet. Reusing it when
/// a wait is canceled (for example when a pipelined session ends on an RPC error before a queued
/// request's backoff sleep finishes) keeps the next retry from skipping a step of `iter`.
pub(crate) struct ActiveBackoff {
    iter: Backoff,
    pending: Option<Duration>,
}

impl ActiveBackoff {
    fn new(iter: Backoff) -> Self {
        Self { iter, pending: None }
    }

    pub(crate) fn next_or_pending(&mut self) -> Duration {
        *self.pending.get_or_insert_with(|| self.iter.next().unwrap_or(EXHAUSTED_BACKOFF_DELAY))
    }

    pub(crate) fn complete_pending(&mut self) {
        self.pending = None;
    }
}

/// Coordinates rank accumulation and the shared [`Backoff`] iterator for a
/// replication session.
///
/// Owned by `ReplicationCore`. The request-stream generator receives a
/// [`BackoffConsumer`] that samples delays and wakes on `reset_rx` for both
/// external resets and [`Self::on_success`].
pub(crate) struct BackoffState<C>
where C: RaftTypeConfig
{
    rank: u64,
    inner: Arc<Mutex<Option<ActiveBackoff>>>,
    /// Shared with [`ReplicationHandle`](crate::replication::replication_handle::ReplicationHandle)
    /// so both external resets and [`Self::on_success`] wake any waiting [`BackoffConsumer`]
    /// through the same `reset_rx` channel. Wrapped in a `Mutex` so `BackoffState` stays `Sync`
    /// for any `Watch::Sender` implementation.
    reset_tx: Arc<Mutex<WatchSenderOf<C, ()>>>,
}

impl<C> BackoffState<C>
where C: RaftTypeConfig
{
    pub(crate) fn new(reset_tx: Arc<Mutex<WatchSenderOf<C, ()>>>) -> Self {
        Self {
            rank: 0,
            inner: Arc::new(Mutex::new(None)),
            reset_tx,
        }
    }

    /// Returns a consumer handle for sampling delays and handling resets or cancellation.
    pub(crate) fn consumer(
        &self,
        reset_rx: WatchReceiverOf<C, ()>,
        cancel_rx: WatchReceiverOf<C, ()>,
    ) -> BackoffConsumer<C> {
        BackoffConsumer {
            inner: self.inner.clone(),
            reset_rx,
            cancel_rx,
        }
    }

    /// Called when a replication RPC succeeds: clears `rank` and `inner` and signals `reset_tx`
    /// to wake any waiting [`BackoffConsumer`].
    ///
    /// Clearing `inner` and signaling `reset_tx` here is critical — a pipelined request stream
    /// may already be sleeping on the next backoff delay while the first request is in flight,
    /// and the outer main loop cannot run while a stream session is active (see
    /// [issue #1723](https://github.com/databendlabs/openraft/issues/1723) and
    /// [issue #2558](https://github.com/databendlabs/openraft/issues/2558)).
    ///
    /// Fast path: `rank == 0` implies `inner` is already `None`, so we skip the
    /// lock on the common hot path of successive successes.
    pub(crate) fn on_success(&mut self) {
        if self.rank == 0 {
            return;
        }
        self.rank = 0;
        *self.inner.lock().unwrap() = None;
        self.reset_tx.lock().unwrap().send(()).ok();
    }

    /// Called when a replication RPC fails; `weight` is the error's backoff rank.
    pub(crate) fn on_error(&mut self, weight: u64) {
        self.rank += weight;
    }

    /// Dispatches to [`Self::on_success`] or [`Self::on_error`] based on the RPC
    /// outcome, extracting the error weight from [`RPCError::backoff_rank`].
    pub(crate) fn observe<T>(&mut self, result: &Result<T, RPCError<C>>) {
        match result {
            Ok(_) => self.on_success(),
            Err(e) => self.on_error(e.backoff_rank()),
        }
    }

    /// Reconciles `inner` with `rank` before starting a new stream session:
    /// - If `rank` exceeds the threshold, enables backoff (if not already active).
    /// - Otherwise, clears backoff.
    pub(crate) fn reconcile(&self, backoff_factory: impl FnOnce() -> Backoff) {
        let mut inner = self.inner.lock().unwrap();
        if self.rank > BACKOFF_RANK_THRESHOLD {
            if inner.is_none() {
                *inner = Some(ActiveBackoff::new(backoff_factory()));
            }
        } else {
            *inner = None;
        }
    }

    #[cfg(test)]
    fn is_enabled(&self) -> bool {
        self.inner.lock().unwrap().is_some()
    }

    #[cfg(test)]
    fn rank(&self) -> u64 {
        self.rank
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::engine::testing::UTConfig;
    use crate::type_config::TypeConfigExt;

    fn make_test_backoff() -> Backoff {
        Backoff::new(std::iter::repeat(Duration::from_millis(200)))
    }

    fn new_state() -> (BackoffState<UTConfig>, WatchReceiverOf<UTConfig, ()>) {
        let (reset_tx, reset_rx) = UTConfig::<()>::watch_channel(());
        (BackoffState::new(Arc::new(Mutex::new(reset_tx))), reset_rx)
    }

    #[test]
    fn on_error_accumulates_rank_and_reconcile_enables_backoff() {
        let (mut state, _reset_rx) = new_state();

        tracing::info!("Keep backoff disabled from rank 0 through rank 20");
        {
            let rank = state.rank();
            let enabled = state.is_enabled();
            assert_eq!(rank, 0);
            assert!(!enabled);

            for expected_rank in (2..=20).step_by(2) {
                state.on_error(2);
                state.reconcile(make_test_backoff);

                let rank = state.rank();
                let enabled = state.is_enabled();
                assert_eq!(rank, expected_rank);
                assert!(!enabled, "backoff must stay disabled at rank {rank}");
            }
        }

        tracing::info!("Enable backoff when the eleventh error raises the rank to 22");
        {
            state.on_error(2);
            state.reconcile(make_test_backoff);

            let rank = state.rank();
            let enabled = state.is_enabled();
            assert_eq!(rank, 22);
            assert!(enabled, "backoff must be enabled at rank {rank}");
        }
    }

    /// Reproduces issue #1723.
    ///
    /// During an active stream session, `on_success` is called on every successful
    /// response, but `reconcile` is only called in the outer main loop and does not
    /// run until the stream session ends. If `on_success` does not itself clear
    /// `inner`, the shared [`Backoff`] remains `Some` indefinitely and every
    /// subsequent request pays the full backoff sleep.
    ///
    /// The invariant this test asserts: **after a successful RPC, the state is
    /// fully reset — both `rank` and `inner` — without relying on an external
    /// reconciliation step.**
    #[test]
    fn on_success_clears_backoff_without_external_reconcile() {
        let (mut state, _reset_rx) = new_state();

        // 1. Errors accumulate and backoff is enabled (via reconcile at the top of the main loop
        //    before a stream session starts).
        state.on_error(100);
        state.reconcile(make_test_backoff);
        assert!(state.is_enabled(), "precondition: backoff is enabled");

        // 2. A successful response is received inside the stream session — the only signal that
        //    reaches the backoff state during the session is on_success.
        state.on_success();

        assert_eq!(state.rank(), 0, "rank must be reset on success");
        assert!(
            !state.is_enabled(),
            "backoff must be cleared on success, not left for an external reconcile call \
             that does not run during an active stream session"
        );
    }

    /// `observe` dispatches to `on_success` or `on_error` based on the [`Result`]
    /// variant, using [`RPCError::backoff_rank`] to determine the error weight.
    #[test]
    fn observe_dispatches_to_on_success_or_on_error() {
        use crate::errors::Unreachable;

        let (mut state, _reset_rx) = new_state();

        // Err arm: accumulates rank using the error's `backoff_rank` (100 for Unreachable).
        let err: Result<(), RPCError<UTConfig>> = Err(RPCError::Unreachable(Unreachable::<UTConfig>::from_string("x")));
        state.observe(&err);
        assert_eq!(state.rank(), 100, "err arm: rank accumulated from Unreachable weight");

        // Bring backoff into the enabled state before the Ok arm.
        state.reconcile(make_test_backoff);
        assert!(state.is_enabled(), "precondition: backoff is enabled");

        // Ok arm: clears rank and inner (the fix for issue #1723).
        let ok: Result<(), RPCError<UTConfig>> = Ok(());
        state.observe(&ok);
        assert_eq!(state.rank(), 0, "ok arm: rank reset");
        assert!(!state.is_enabled(), "ok arm: inner cleared");
    }
}
