use std::fmt;

use openraft_macros::since;

use crate::Raft;
use crate::RaftTypeConfig;
use crate::storage::RaftStateMachine;

/// A Raft node that [`Raft::build()`] has built but not started.
///
/// [`Raft::build()`] reads storage and recovers the initial state, but starts no Raft task. Until
/// [`run()`](Self::run) starts them, RaftCore handles no request and the node does not campaign.
/// A request sent through [`raft()`](Self::raft) waits until then.
///
/// Before 0.10.3, [`Raft::build()`] returned the [`Raft`] handle itself, and `Raft::run()`
/// started it. Now only this value can start the node: `run()` consumes it, and it is not
/// [`Clone`]:
///
/// ```compile_fail,E0277
/// use openraft::RaftTypeConfig;
/// use openraft::UnstartedRaft;
/// use openraft::storage::RaftStateMachine;
///
/// fn assert_clone<T>()
/// where T: Clone {
/// }
///
/// fn check<C, SM>()
/// where
///     C: RaftTypeConfig,
///     SM: RaftStateMachine<C>,
/// {
///     assert_clone::<UnstartedRaft<C, SM>>();
/// }
/// ```
///
/// [`Raft`] has no public `run()`, so a handle that [`raft()`](Self::raft) returns cannot start
/// the node:
///
/// ```compile_fail,E0624
/// use openraft::Raft;
/// use openraft::RaftTypeConfig;
/// use openraft::storage::RaftStateMachine;
///
/// fn start<C, SM>(raft: &Raft<C, SM>)
/// where
///     C: RaftTypeConfig,
///     SM: RaftStateMachine<C>,
/// {
///     raft.run();
/// }
/// ```
///
/// Dropping this value without calling `run()` leaves the node unstarted.
#[since(version = "0.10.3")]
pub struct UnstartedRaft<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    raft: Raft<C, SM>,
}

impl<C, SM> UnstartedRaft<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    pub(in crate::raft) fn new(raft: Raft<C, SM>) -> Self {
        Self { raft }
    }

    /// Return the handle of the node, for the components that need it before the node starts.
    ///
    /// A clone of the handle keeps working after [`run()`](Self::run). A node shut down through
    /// it before `run()` stays stopped.
    #[since(version = "0.10.3")]
    pub fn raft(&self) -> &Raft<C, SM> {
        &self.raft
    }

    /// Start the Raft tasks of the node, and return its handle.
    ///
    /// A node shut down before this call stays stopped. The node stops once every [`Raft`]
    /// handle is dropped, so keep the returned handle or a clone of it.
    #[since(version = "0.10.3")]
    #[must_use = "the node stops once every `Raft` handle is dropped"]
    pub fn run(self) -> Raft<C, SM> {
        self.raft.run();
        self.raft
    }
}

impl<C, SM> fmt::Debug for UnstartedRaft<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnstartedRaft").field("raft", &self.raft).finish()
    }
}
