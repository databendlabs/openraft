use std::error::Error;

use crate::RaftTypeConfig;
use crate::errors::ErrorSource;

/// Error indicating a node is unreachable, so retries should wait.
///
/// When log replication or snapshot transmission gets this error, it backs off before it sends to
/// the node again, with the delays of the network's [`backoff()`], or of
/// [`Config::backoff`] when the network provides none. A [`NetworkError`] instead is retried at
/// once until several fail in a row.
///
/// [`backoff()`]: crate::network::RaftNetworkV2::backoff
/// [`Config::backoff`]: crate::Config::backoff
/// [`NetworkError`]: crate::errors::NetworkError
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
#[error("Unreachable node: {source}")]
pub struct Unreachable<C>
where C: RaftTypeConfig
{
    source: C::ErrorSource,
}

impl<C> Unreachable<C>
where C: RaftTypeConfig
{
    /// Create a new Unreachable error from an error.
    pub fn new<E>(e: &E) -> Self
    where E: Error + 'static {
        Self {
            source: C::ErrorSource::from_error(e),
        }
    }

    /// Create an Unreachable error from a string message.
    pub fn from_string(msg: impl ToString) -> Self {
        Self {
            source: C::ErrorSource::from_string(msg),
        }
    }
}
