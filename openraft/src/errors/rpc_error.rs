use std::error::Error;

use crate::RaftTypeConfig;
use crate::errors::ForwardToLeader;
use crate::errors::Infallible;
use crate::errors::NetworkError;
use crate::errors::RaftError;
use crate::errors::RemoteError;
use crate::errors::Timeout;
use crate::errors::Unreachable;
use crate::try_as_ref::TryAsRef;

/// Error occurs when invoking a remote raft API.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
// C already has serde bound.
// E still needs additional serde bound.
// `serde(bound="")` does not work in this case.
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(bound(serialize = "E: serde::Serialize")),
    serde(bound(deserialize = "E: for <'d> serde::Deserialize<'d>"))
)]
pub enum RPCError<C, E = Infallible>
where
    C: RaftTypeConfig,
    E: Error,
{
    /// The RPC request timed out.
    #[error(transparent)]
    Timeout(#[from] Timeout<C>),

    /// The node is unreachable, and a retry should wait; see [`Unreachable`].
    #[error(transparent)]
    Unreachable(#[from] Unreachable<C>),

    /// A transient transport failure, which a retry may get past; see [`NetworkError`].
    #[error(transparent)]
    Network(#[from] NetworkError<C>),

    /// The remote node returned an error.
    #[error(transparent)]
    RemoteError(#[from] RemoteError<C, E>),
}

impl<C, E> RPCError<C, E>
where
    C: RaftTypeConfig,
    E: Error,
{
    /// Returns the weight this error adds to the error rank of a log replication stream.
    ///
    /// The stream adds up the weights of the failures since its last success, and backs off when
    /// it opens its next session with a rank above a threshold, 20: so one `Unreachable` or
    /// `RemoteError` (100) enables backoff, while `Timeout` and `Network` errors (2) do so only
    /// after more than ten in a row. The weight only decides whether to back off; the
    /// [`Backoff`] iterator gives the delays.
    ///
    /// [`Backoff`]: crate::network::Backoff
    pub(crate) fn backoff_rank(&self) -> u64 {
        match &self {
            RPCError::Timeout(_) => 2,
            RPCError::Unreachable(_unreachable) => 100,
            RPCError::Network(_) => 2,
            RPCError::RemoteError(_) => 100,
        }
    }
}

impl<C, E> RPCError<C, RaftError<C, E>>
where
    C: RaftTypeConfig,
    E: Error,
{
    /// Return a reference to ForwardToLeader error if Self::RemoteError contains one.
    pub fn forward_to_leader(&self) -> Option<&ForwardToLeader<C>>
    where E: TryAsRef<ForwardToLeader<C>> {
        match self {
            RPCError::Timeout(_) => None,
            RPCError::Unreachable(_) => None,
            RPCError::Network(_) => None,
            RPCError::RemoteError(remote_err) => remote_err.source.forward_to_leader(),
        }
    }
}

impl<C> RPCError<C>
where C: RaftTypeConfig
{
    /// Convert to a [`RPCError`] with [`RaftError`] as the error type.
    pub fn with_raft_error<E>(self) -> RPCError<C, RaftError<C, E>>
    where E: Error {
        match self {
            RPCError::Timeout(e) => RPCError::Timeout(e),
            RPCError::Unreachable(e) => RPCError::Unreachable(e),
            RPCError::Network(e) => RPCError::Network(e),
        }
    }
}
