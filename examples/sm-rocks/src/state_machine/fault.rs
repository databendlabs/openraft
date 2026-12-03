//! Test-only failures and pauses scoped to one store directory, including blocking worker threads.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use futures::channel::oneshot;

static FAILURES: Mutex<BTreeMap<PathBuf, &'static str>> = Mutex::new(BTreeMap::new());
static PAUSES: Mutex<BTreeMap<PathBuf, PausedPoint>> = Mutex::new(BTreeMap::new());
pub(super) static CRASH_ARMED: AtomicBool = AtomicBool::new(false);

/// How long a paused thread waits for the test to release it before it fails the operation.
const PAUSE_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct Failure(PathBuf);

impl Failure {
    pub(super) fn new(base: &Path, point: &'static str) -> Self {
        let base = fs::canonicalize(base).unwrap();
        let previous = FAILURES.lock().unwrap().insert(base.clone(), point);
        assert_eq!(None, previous);
        Self(base)
    }
}

impl Drop for Failure {
    fn drop(&mut self) {
        FAILURES.lock().unwrap().remove(&self.0);
    }
}

/// Stops the first thread that reaches one point of one store directory until the test
/// releases it.
pub(super) struct Pause {
    base: PathBuf,
    reached: Option<oneshot::Receiver<()>>,
    release: mpsc::Sender<()>,
}

/// The registered side of a [`Pause`], taken by the thread that reaches the point.
struct PausedPoint {
    point: &'static str,
    reached: oneshot::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl Pause {
    pub(super) fn new(base: &Path, point: &'static str) -> Self {
        let base = fs::canonicalize(base).unwrap();
        let (reached_tx, reached_rx) = oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let paused = PausedPoint {
            point,
            reached: reached_tx,
            release: release_rx,
        };
        let previous = PAUSES.lock().unwrap().insert(base.clone(), paused);
        assert!(previous.is_none());
        Self {
            base,
            reached: Some(reached_rx),
            release: release_tx,
        }
    }

    /// Wait until a thread stops at the point.
    pub(super) async fn reached(&mut self) {
        let reached = self.reached.take().expect("wait for the pause once");
        reached.await.unwrap();
    }

    /// Let the stopped thread continue; does nothing when it already gave up waiting.
    pub(super) fn release(&self) {
        self.release.send(()).ok();
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        PAUSES.lock().unwrap().remove(&self.base);
    }
}

pub(crate) fn check(base: &Path, point: &str) -> io::Result<()> {
    let failure = FAILURES.lock().unwrap().get(base).copied();
    if failure == Some(point) {
        return Err(io::Error::other(format!("injected failure: {point}")));
    }
    let paused = {
        let mut pauses = PAUSES.lock().unwrap();
        let matches = pauses.get(base).is_some_and(|paused| paused.point == point);
        if matches { pauses.remove(base) } else { None }
    };
    if let Some(paused) = paused {
        paused.reached.send(()).ok();
        if let Err(RecvTimeoutError::Timeout) = paused.release.recv_timeout(PAUSE_TIMEOUT) {
            return Err(io::Error::other(format!("pause was not released: {point}")));
        }
    }
    let selected = std::env::var("OPENRAFT_CRASH_POINT").ok();
    let directory = std::env::var_os("OPENRAFT_CRASH_STORE").map(PathBuf::from);
    if CRASH_ARMED.load(Ordering::Relaxed) && selected.as_deref() == Some(point) && directory.as_deref() == Some(base) {
        let pending = base.join("boundary-pending");
        fs::write(&pending, point)?;
        fs::rename(pending, base.join("boundary-reached"))?;
        loop {
            std::thread::park();
        }
    }
    Ok(())
}
