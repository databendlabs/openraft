use std::fmt;
use std::io;

use crate::typ::Fatal;

/// Why a read route served no value.
///
/// A read route answers either variant with `500 Internal Server Error` and the error's message.
#[derive(Debug)]
pub enum ReadError {
    /// No reply came from Raft: it stopped on this node, or its state-machine worker stopped
    /// before it answered.
    Fatal(Fatal),

    /// The state machine's RocksDB database failed the read, for example because a dropped
    /// snapshot installation fenced it, or because a stored value did not decode.
    StateMachine(io::Error),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fatal(e) => write!(f, "Raft stopped: {e}"),
            Self::StateMachine(e) => write!(f, "state machine read failed: {e}"),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Fatal(e) => Some(e),
            Self::StateMachine(e) => Some(e),
        }
    }
}
