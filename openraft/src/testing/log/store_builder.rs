use openraft_macros::add_async_trait;
use openraft_macros::since;

use crate::RaftTypeConfig;
use crate::StorageError;
use crate::storage::RaftLogStorage;
use crate::storage::RaftStateMachine;

/// The trait to build a [`RaftLogStorage`] and [`RaftStateMachine`] implementation.
///
/// The generic parameter `C` is type config for a `RaftLogStorage` and `RaftStateMachine`
/// implementation,
/// `LS` is the type that implements `RaftLogStorage`,
/// `SM` is the type that implements `RaftStateMachine`,
/// and `G` is a guard type that keeps the resources of one built pair alive, and cleans them up
/// when dropped.
///
/// The test suite calls [`build`](StoreBuilder::build) for every test case, and a case may call it
/// again while the guard of an earlier call is still alive: the snapshot-transfer test builds a
/// leader pair and a follower pair side by side. Each call must return an empty log store and
/// state machine that share no data with the pair of any other call. A store on disk needs a new
/// directory for each call, and an in-memory store needs new state, not a handle to a shared one.
///
/// By default, `G` is a trivial guard `()`. To test a store that is backed by a folder on disk, `G`
/// could be the dropper of the temp-dir that stores data.
#[add_async_trait]
pub trait StoreBuilder<C, LS, SM, G = ()>: Send + Sync
where
    C: RaftTypeConfig,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
{
    /// Build a new, empty [`RaftLogStorage`] and [`RaftStateMachine`], independent of those of
    /// every other call, and the guard that keeps their resources alive.
    async fn build(&self) -> Result<(G, LS, SM), StorageError<C>>;

    /// Close `log_store` and open it again from the data it wrote, as a restart of the node does.
    ///
    /// `guard` is the one that [`build`](StoreBuilder::build) returned with `log_store`. The model
    /// test of the [`Suite`](crate::testing::log::Suite) reopens a store between its calls, and
    /// requires the reopened store to read back every call that returned before: the entries,
    /// the purge boundary, the vote, and the committed log ID if the store saves it.
    ///
    /// The default returns `log_store` as it is, for a store that has nothing to reopen from, such
    /// as one in memory.
    #[since(version = "0.10.3")]
    async fn reopen(&self, guard: &G, log_store: LS) -> Result<LS, StorageError<C>> {
        let _ = guard;
        Ok(log_store)
    }
}
