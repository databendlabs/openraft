use std::error::Error;

use crate::RaftTypeConfig;
use crate::errors::ErrorSource;

/// A transient transport failure, such as a lost connection or a failed send, that sending the
/// request again may get past.
///
/// Log replication and snapshot transmission retry such a failure at once, and back off only
/// after more than ten fail in a row. Other RPCs, such as votes and heartbeats, are not retried
/// this way. Return [`Unreachable`] instead for a node that a retry would not reach soon.
///
/// [`Unreachable`]: crate::errors::Unreachable
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
#[error("NetworkError: {source}")]
pub struct NetworkError<C>
where C: RaftTypeConfig
{
    source: C::ErrorSource,
}

impl<C> NetworkError<C>
where C: RaftTypeConfig
{
    /// Create a new NetworkError from an error.
    pub fn new<E>(e: &E) -> Self
    where E: Error + 'static {
        Self {
            source: C::ErrorSource::from_error(e),
        }
    }

    /// Create a NetworkError from a string message.
    pub fn from_string(msg: impl ToString) -> Self {
        Self {
            source: C::ErrorSource::from_string(msg),
        }
    }
}
