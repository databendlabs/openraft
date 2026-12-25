use std::cmp::Ordering;
#[cfg(test)]
use std::future::Future;
#[cfg(test)]
use std::time::Duration;

use openraft_rt_tokio::TokioRuntime;

use crate::AsyncRuntime;
use crate::Node;
use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::impls::NoTimestamp;
use crate::timestamp::RaftTimestamp;
use crate::type_config::alias::LeaderIdOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::NodeIdOf;
use crate::vote::RaftLeaderIdExt;

/// Trivial Raft type config for Engine-related unit tests,
/// with an optional custom node type `N` for the Node type.
///
/// `RT` is the async runtime. A test that needs a hook in the runtime, or a seeded random number
/// generator, picks a test runtime here instead of declaring its own type config.
///
/// `TS` is the timestamp type of the entries. A test of entry timestamps picks `u64`.
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct UTConfig<N = (), RT = TokioRuntime, TS = NoTimestamp> {
    _p: std::marker::PhantomData<fn() -> (N, RT, TS)>,
}

// `RaftTypeConfig` requires these traits. A derive would also require them of `N`, `RT` and `TS`:
// node types such as `BasicNode` are not `Ord`, and runtimes are not `Eq`.
impl<N, RT, TS> PartialEq for UTConfig<N, RT, TS> {
    fn eq(&self, other: &Self) -> bool {
        self._p == other._p
    }
}

impl<N, RT, TS> Eq for UTConfig<N, RT, TS> {}

impl<N, RT, TS> PartialOrd for UTConfig<N, RT, TS> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<N, RT, TS> Ord for UTConfig<N, RT, TS> {
    fn cmp(&self, other: &Self) -> Ordering {
        self._p.cmp(&other._p)
    }
}

impl<N, RT, TS> Default for UTConfig<N, RT, TS> {
    fn default() -> Self {
        Self {
            _p: std::marker::PhantomData,
        }
    }
}

impl<N, RT, TS> Clone for UTConfig<N, RT, TS> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<N, RT, TS> Copy for UTConfig<N, RT, TS> {}

impl<N, RT, TS> RaftTypeConfig for UTConfig<N, RT, TS>
where
    N: Node,
    RT: AsyncRuntime,
    TS: RaftTimestamp,
{
    type D = u64;
    type R = ();
    type NodeId = u64;
    type Node = N;
    type Term = u64;
    type LeaderId = crate::impls::leader_id_adv::LeaderId<u64, u64>;
    type Vote = crate::impls::Vote<Self::LeaderId>;
    type Membership = crate::impls::Membership<u64, N>;
    type MembershipEdit = crate::impls::ChangeMembers<Self::NodeId, Self::Node>;
    type Timestamp = TS;
    type Payload = crate::impls::EntryPayload<Self::D, Self::Membership>;
    type AsyncRuntime = RT;
    type Responder<T>
        = crate::impls::OneshotResponder<Self, T>
    where T: OptionalSend + 'static;
    type Batch<T>
        = crate::impls::InlineBatch<T>
    where T: OptionalSend + 'static;
    type ErrorSource = anyerror::AnyError;
}

/// Type alias for the LeaderId used in unit tests.
#[cfg(test)]
pub(crate) type UTLeaderId = crate::impls::leader_id_adv::LeaderId<u64, u64>;

/// Type alias for the CommittedLeaderId used in unit tests.
///
/// For `leader_id_adv`, `Committed = Self`, so this is the same as `UTLeaderId`.
#[cfg(test)]
pub(crate) type UtClid = UTLeaderId;

/// Builds a log id, for testing purposes.
pub(crate) fn log_id(term: u64, node_id: NodeIdOf<UTConfig>, index: u64) -> LogIdOf<UTConfig> {
    LogIdOf::<UTConfig>::new(LeaderIdOf::<UTConfig>::new_committed(term, node_id), index)
}

/// Runs `body` on a current-thread Tokio runtime whose clock starts paused, and returns its output.
///
/// The clock moves when `body` calls `tokio::time::advance()`, or by itself to the next timer once
/// every task waits. So a sleep or timeout takes no wall-clock time, and a test does not depend on
/// how fast the host schedules its tasks. `body` runs in a `LocalSet`, which `spawn()` needs with
/// the `single-threaded` feature. It panics if `body` does not finish within a minute of the paused
/// clock, which the runtime reaches at once if `body` hangs.
#[cfg(test)]
pub(crate) fn run_paused<F, T>(body: F) -> T
where F: Future<Output = T> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("build a current-thread runtime with a paused clock");
    let local = tokio::task::LocalSet::new();
    let finished = local.block_on(&runtime, async {
        tokio::time::timeout(Duration::from_secs(60), body).await
    });
    finished.expect("the test body did not finish within a minute of the paused clock")
}
