use std::fmt::Debug;
use std::io;

use openraft_macros::add_async_trait;
use openraft_macros::since;

use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::storage::RaftLogStorage;
use crate::storage::RaftStateMachine;
use crate::testing::log::StoreBuilder;
use crate::type_config::alias::EntryOf;

/// Application fixtures for the optional [`ApplicationSuite`](super::ApplicationSuite).
///
/// Supply a nonempty workload with fixed log IDs and independently defined responses and state.
/// The suite applies the same ordered entries in one `apply()` call, one entry per call, and in
/// uneven groups, and compares every grouping with the same expected responses and final state.
/// Regrouping entries must not change what a correct state machine returns or stores. The suite
/// then applies the entries once more with no responder, as a follower does, and compares the
/// final state with the same expected state: what is stored must not depend on whether a client
/// waits for the entry.
///
/// Include commands that depend on earlier ones, such as a compare-and-set of a key that an earlier
/// entry wrote. A later command must observe the effects of every earlier entry, including those
/// applied in a previous `apply()` call. With such commands in the workload, a state machine that
/// loses or reorders effects at a call boundary returns a response or state that differs from the
/// expected one.
#[add_async_trait]
#[since(version = "0.10.1")]
pub trait ApplicationStoreBuilder<C, LS, SM, G = ()>: StoreBuilder<C, LS, SM, G>
where
    C: RaftTypeConfig,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
{
    /// Complete logical application state, excluding storage layout and cached metadata.
    #[since(version = "0.10.1")]
    type State: Debug + Eq + OptionalSend;

    /// Return a fresh copy of the workload for each grouping.
    #[since(version = "0.10.1")]
    fn entries(&self) -> Vec<EntryOf<C>>;

    /// Return the independently expected response for every workload entry.
    #[since(version = "0.10.1")]
    fn expected_responses(&self) -> Vec<C::R>;

    /// Return the independently expected final logical state.
    #[since(version = "0.10.1")]
    fn expected_state(&self) -> Self::State;

    /// Read the complete logical application state.
    #[since(version = "0.10.1")]
    async fn read_state(&self, state_machine: &mut SM) -> Result<Self::State, io::Error>;
}
