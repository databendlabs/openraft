//! The background persistence of `--apply-background-io`.

use std::future::Future;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;

use tokio::sync::Semaphore;
use tokio::sync::oneshot;

/// Tasks that persist `apply()` calls after the calls return.
///
/// `apply()` publishes the effects of its entries, hands its persistence and its client responses
/// to a task, and returns, so the next `apply()` call runs while the persistence of earlier ones is
/// pending. At most `limit` tasks are pending at once: [`Self::submit`] waits for a free slot.
///
/// The tasks persist concurrently, but each one sends its responses only after every earlier task
/// has sent its own, so the acknowledged entries are always a prefix of the log. A task whose
/// persistence fails sends no response, nor does any later task, and the next `apply()` call
/// returns the failure.
pub(crate) struct BackgroundIo {
    limit: usize,
    slots: Arc<Semaphore>,
    /// Resolves when the latest task has finished: `true` if it sent its responses.
    last: Mutex<Option<oneshot::Receiver<bool>>>,
    failure: Arc<Mutex<Option<String>>>,
    stats: Arc<Mutex<Stats>>,
}

/// Pending tasks, from the first submission on.
#[derive(Default)]
struct Stats {
    tasks: u64,
    pending_batches: u64,
    pending_entries: u64,
    max_pending_batches: u64,
    max_pending_entries: u64,
    /// The pending batches and entries when each task started, itself included, summed over tasks.
    started_batches: u64,
    started_entries: u64,
}

impl BackgroundIo {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            slots: Arc::new(Semaphore::new(limit)),
            last: Mutex::new(None),
            failure: Arc::new(Mutex::new(None)),
            stats: Arc::new(Mutex::new(Stats::default())),
        }
    }

    /// Return the failure of an earlier task, if one failed.
    pub(crate) fn check(&self) -> io::Result<()> {
        match &*self.failure.lock().unwrap() {
            Some(failure) => Err(io::Error::other(format!("background apply I/O failed: {failure}"))),
            None => Ok(()),
        }
    }

    /// Wait for a free slot, then run `persist` for a batch of `entries` entries in a task, which
    /// calls `respond` once `persist` and every earlier task have succeeded.
    ///
    /// A task that does not respond drops `respond`, and with it the responses it would send.
    pub(crate) async fn submit<P, R>(&self, entries: u64, persist: P, respond: R) -> io::Result<()>
    where
        P: Future<Output = io::Result<()>> + Send + 'static,
        R: FnOnce() + Send + 'static,
    {
        let slot = self.slots.clone().acquire_owned().await.map_err(io::Error::other)?;
        self.stats.lock().unwrap().start(entries);
        let (finished, finish) = oneshot::channel();
        let earlier = self.last.lock().unwrap().replace(finish);
        let failure = self.failure.clone();
        let stats = self.stats.clone();
        tokio::spawn(async move {
            let persisted = persist.await;
            let earlier = match earlier {
                Some(earlier) => earlier.await.map_err(|_| "an earlier task ended without finishing".to_string()),
                None => Ok(true),
            };
            let responded = match (persisted, earlier) {
                (Ok(()), Ok(true)) => {
                    respond();
                    true
                }
                (Ok(()), Ok(false)) => false,
                (Err(error), _) => {
                    failure.lock().unwrap().get_or_insert(error.to_string());
                    false
                }
                (Ok(()), Err(missing)) => {
                    failure.lock().unwrap().get_or_insert(missing);
                    false
                }
            };
            stats.lock().unwrap().finish(entries);
            drop(slot);
            finished.send(responded).ok();
        });
        Ok(())
    }

    pub(crate) fn report(&self) -> serde_json::Value {
        let stats = self.stats.lock().unwrap();
        let mean = |sum: u64| (stats.tasks > 0).then(|| sum as f64 / stats.tasks as f64);
        serde_json::json!({"limit":self.limit,"tasks":stats.tasks,
            "max_pending_batches":stats.max_pending_batches,"max_pending_entries":stats.max_pending_entries,
            "mean_pending_batches":mean(stats.started_batches),"mean_pending_entries":mean(stats.started_entries),
            "pending_batches_at_report":stats.pending_batches})
    }
}

impl Stats {
    fn start(&mut self, entries: u64) {
        self.tasks += 1;
        self.pending_batches += 1;
        self.pending_entries += entries;
        self.max_pending_batches = self.max_pending_batches.max(self.pending_batches);
        self.max_pending_entries = self.max_pending_entries.max(self.pending_entries);
        self.started_batches += self.pending_batches;
        self.started_entries += self.pending_entries;
    }

    fn finish(&mut self, entries: u64) {
        self.pending_batches -= 1;
        self.pending_entries -= entries;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::store::blocking_delay;

    #[tokio::test]
    async fn a_task_responds_only_after_every_earlier_task() -> anyhow::Result<()> {
        let background = BackgroundIo::new(2);
        let order = Arc::new(Mutex::new(Vec::new()));
        let (first_done, first) = oneshot::channel();
        let (second_done, second) = oneshot::channel();

        let slow = blocking_delay(Duration::from_millis(500));
        let first_order = order.clone();
        background
            .submit(1, slow, move || {
                first_order.lock().unwrap().push(1);
                first_done.send(()).ok();
            })
            .await?;
        let fast = blocking_delay(Duration::ZERO);
        let second_order = order.clone();
        background
            .submit(1, fast, move || {
                second_order.lock().unwrap().push(2);
                second_done.send(()).ok();
            })
            .await?;

        tokio::time::timeout(Duration::from_secs(10), second).await??;
        first.await?;
        assert_eq!(vec![1, 2], *order.lock().unwrap());
        assert_eq!(2, background.report()["max_pending_batches"]);
        background.check()?;
        Ok(())
    }

    #[tokio::test]
    async fn submit_waits_for_a_free_slot() -> anyhow::Result<()> {
        let background = BackgroundIo::new(1);
        let (first_done, mut first) = oneshot::channel();

        let slow = blocking_delay(Duration::from_millis(50));
        background.submit(3, slow, move || first_done.send(()).unwrap()).await?;
        background.submit(5, async { Ok(()) }, || {}).await?;

        let responded = first.try_recv();
        assert_eq!(Ok(()), responded, "the second submission took the only slot first");
        let report = background.report();
        assert_eq!(1, report["max_pending_batches"]);
        assert_eq!(5, report["max_pending_entries"]);
        assert_eq!(2, report["tasks"]);
        Ok(())
    }

    #[tokio::test]
    async fn a_failure_drops_its_responses_and_every_later_one() -> anyhow::Result<()> {
        let background = BackgroundIo::new(2);
        let (first_done, first) = oneshot::channel::<()>();
        let (second_done, second) = oneshot::channel::<()>();

        let failed = async { Err(io::Error::other("disk gone")) };
        background.submit(1, failed, move || first_done.send(()).unwrap()).await?;
        background.submit(1, async { Ok(()) }, move || second_done.send(()).unwrap()).await?;

        let timeout = Duration::from_secs(10);
        let first = tokio::time::timeout(timeout, first).await?;
        let second = tokio::time::timeout(timeout, second).await?;
        assert!(first.is_err(), "the failed task responded");
        assert!(second.is_err(), "a task after the failed one responded");
        let error = background.check().unwrap_err();
        assert_eq!("background apply I/O failed: disk gone", error.to_string());
        Ok(())
    }
}
