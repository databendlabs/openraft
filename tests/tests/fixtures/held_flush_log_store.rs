use std::io;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::Context;
use openraft::LogState;
use openraft::OptionalSend;
use openraft::alias::EntryOf;
use openraft::alias::LogIdOf;
use openraft::alias::MpscReceiverOf;
use openraft::alias::MpscSenderOf;
use openraft::alias::OneshotReceiverOf;
use openraft::alias::OneshotSenderOf;
use openraft::alias::VoteOf;
use openraft::async_runtime::MpscReceiver;
use openraft::async_runtime::MpscSender;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::type_config::OneshotSender;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::MemLogStore;
use crate::fixtures::WAIT_TIMEOUT;

/// How many flush callbacks the channel to [`HeldFlushes`] buffers before a held append waits.
const HELD_CAPACITY: usize = 64;

/// Which appends a [`HeldFlushLogStore`] holds the flush of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// Report every flush at once.
    Nothing,
    /// Hold the flush of the next `n` appends, then report flushes at once again.
    Next(usize),
    /// Hold the flush of every append.
    Every,
}

/// The ends of a [`HeldFlushLogStore`] vote-save gate that the test holds.
pub struct HeldVoteSave {
    /// Resolves once the held `save_vote()` is entered.
    pub entered: OneshotReceiverOf<TypeConfig, ()>,

    /// Lets the held `save_vote()` continue. Dropping it lets it continue too.
    pub release: OneshotSenderOf<TypeConfig, ()>,
}

/// The store's ends of a vote-save gate: the sender of `entered` and the receiver of `release`.
type VoteSaveGate = (OneshotSenderOf<TypeConfig, ()>, OneshotReceiverOf<TypeConfig, ()>);

/// A log store that stores each append at once but, for the appends that its [`Hold`] selects,
/// hands the flush callback to the test through [`HeldFlushes`] instead of reporting the flush.
///
/// A held append is readable at once, as `RaftLogStorage::append()` requires. The store can also
/// hold its next vote save; see [`HeldFlushes::hold_next_vote_save`].
pub struct HeldFlushLogStore {
    inner: MemLogStore,
    hold: Arc<Mutex<Hold>>,
    vote_save_gate: Arc<Mutex<Option<VoteSaveGate>>>,
    flushes: MpscSenderOf<TypeConfig, IOFlushed<TypeConfig>>,
}

/// The test's end of a [`HeldFlushLogStore`]: it receives the held flush callbacks, in append
/// order, and controls what the store holds.
pub struct HeldFlushes {
    hold: Arc<Mutex<Hold>>,
    vote_save_gate: Arc<Mutex<Option<VoteSaveGate>>>,
    flushes: MpscReceiverOf<TypeConfig, IOFlushed<TypeConfig>>,
}

impl HeldFlushLogStore {
    /// Wraps `inner`, holding the flushes that `hold` selects.
    pub fn new(inner: MemLogStore, hold: Hold) -> (Self, HeldFlushes) {
        let hold = Arc::new(Mutex::new(hold));
        let vote_save_gate = Arc::new(Mutex::new(None));
        let (tx, rx) = TypeConfig::mpsc(HELD_CAPACITY);
        let store = Self {
            inner,
            hold: hold.clone(),
            vote_save_gate: vote_save_gate.clone(),
            flushes: tx,
        };
        let held = HeldFlushes {
            hold,
            vote_save_gate,
            flushes: rx,
        };
        (store, held)
    }

    /// Whether to hold the flush of the append that is starting, counting it against
    /// [`Hold::Next`].
    fn holds_next_append(&self) -> bool {
        let mut hold = self.hold.lock().unwrap();
        match *hold {
            Hold::Nothing | Hold::Next(0) => false,
            Hold::Next(n) => {
                *hold = if n > 1 { Hold::Next(n - 1) } else { Hold::Nothing };
                true
            }
            Hold::Every => true,
        }
    }
}

impl HeldFlushes {
    /// Changes which later appends the store holds the flush of.
    pub fn hold(&self, hold: Hold) {
        *self.hold.lock().unwrap() = hold;
    }

    /// Holds the store's next `save_vote()` until the test releases it.
    pub fn hold_next_vote_save(&self) -> HeldVoteSave {
        let (entered_tx, entered) = TypeConfig::oneshot();
        let (release, release_rx) = TypeConfig::oneshot();
        *self.vote_save_gate.lock().unwrap() = Some((entered_tx, release_rx));
        HeldVoteSave { entered, release }
    }

    /// Waits, up to [`WAIT_TIMEOUT`], for the flush callback of the next held append.
    pub async fn next(&mut self) -> anyhow::Result<IOFlushed<TypeConfig>> {
        let flush = TypeConfig::timeout(WAIT_TIMEOUT, self.flushes.recv()).await?;
        flush.context("the log store is dropped")
    }

    /// Returns the flush callback of a held append that the store has handed over, without waiting.
    pub fn try_next(&mut self) -> Option<IOFlushed<TypeConfig>> {
        self.flushes.try_recv().ok()
    }
}

impl RaftLogStorage<TypeConfig> for HeldFlushLogStore {
    type LogReader = MemLogStore;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        self.inner.get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.inner.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<TypeConfig>) -> Result<(), io::Error> {
        let gate = self.vote_save_gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.send(()).ok();
            // A dropped sender releases the vote save too.
            release.await.ok();
        }
        self.inner.save_vote(vote).await
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        self.inner.save_committed(committed).await
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<TypeConfig>>, io::Error> {
        self.inner.read_committed().await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        if !self.holds_next_append() {
            return self.inner.append(entries, callback).await;
        }
        self.inner.append(entries, IOFlushed::noop()).await?;
        self.flushes.send(callback).await.expect("the test keeps HeldFlushes");
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        self.inner.truncate_after(last_log_id).await
    }

    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        self.inner.purge(log_id).await
    }
}
