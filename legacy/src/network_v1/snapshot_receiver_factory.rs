use std::io;

use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::storage::RaftStateMachine;
use openraft_macros::add_async_trait;
use openraft_macros::since;

/// Creates writable handles for receiving snapshots through the v1 chunk protocol.
///
/// This trait replaces the former `RaftStateMachine::begin_receiving_snapshot()` capability,
/// keeping legacy snapshot receiver construction out of the core state-machine API. Implement it
/// only for state machines that receive snapshots through the legacy v1 chunk protocol.
///
/// Before, receiver construction was part of every state-machine implementation:
///
/// ```ignore
/// impl RaftStateMachine<TypeConfig> for StateMachine {
///     type SnapshotData = Cursor<Vec<u8>>;
///
///     async fn begin_receiving_snapshot(&mut self) -> io::Result<Self::SnapshotData> {
///         Ok(Cursor::new(Vec::new()))
///     }
///
///     // Other RaftStateMachine items...
/// }
/// ```
///
/// Now, only users of the v1 chunk protocol add a separate capability implementation:
///
/// ```ignore
/// impl RaftStateMachine<TypeConfig> for StateMachine {
///     type SnapshotData = Cursor<Vec<u8>>;
///
///     // Other RaftStateMachine items...
/// }
///
/// impl SnapshotReceiverFactory<TypeConfig> for StateMachine {
///     type SnapshotReceiver = Cursor<Vec<u8>>;
///
///     async fn begin_receiving_snapshot(&mut self) -> io::Result<Self::SnapshotReceiver> {
///         Ok(Cursor::new(Vec::new()))
///     }
/// }
/// ```
#[add_async_trait]
#[since(version = "0.10.0")]
pub trait SnapshotReceiverFactory<C>: RaftStateMachine<C>
where C: RaftTypeConfig
{
    /// Write target for receiving a snapshot from the leader.
    ///
    /// This trait accepts any handle type, but [`ChunkedSnapshotReceiver`] is implemented for
    /// `Raft<C, SM>` only when the handle meets all of these requirements:
    ///
    /// - It is the same type as [`RaftStateMachine::SnapshotData`], because the adapter installs
    ///   the handle it wrote the chunks into as the snapshot.
    /// - It implements Tokio's [`AsyncWrite`], to write each chunk and to complete the writes after
    ///   the last chunk.
    /// - It implements Tokio's [`AsyncSeek`], to move to a chunk's offset and to rewind the handle
    ///   before installation.
    /// - It is [`Unpin`].
    ///
    /// A handle that misses one of them still compiles here, but `Raft::install_snapshot()`
    /// from [`ChunkedSnapshotReceiver`] is then unavailable. The state machine's
    /// [`RaftStateMachine::install_snapshot`] may require more of the same type, such as reading
    /// it back.
    ///
    /// [`ChunkedSnapshotReceiver`]: crate::network_v1::ChunkedSnapshotReceiver
    /// [`AsyncWrite`]: tokio::io::AsyncWrite
    /// [`AsyncSeek`]: tokio::io::AsyncSeek
    #[since(version = "0.10.0", change = "added for legacy v1 snapshot reception")]
    type SnapshotReceiver: OptionalSend + 'static;

    /// Create a new blank snapshot receiver.
    ///
    /// File receivers must be opened for both reading and writing. Create their parent
    /// directory even on a fresh node, and allocate the local name independently of the
    /// peer's transfer ID. The chunk receiver completes writes and rewinds before installation.
    /// Keep the private receive files alive until the completed handle is handed to installation,
    /// or until an abandoned receiver and its pending I/O release them. Durable publication
    /// remains the responsibility of [`RaftStateMachine::install_snapshot`].
    #[since(version = "0.10.0", change = "moved from RaftStateMachine")]
    async fn begin_receiving_snapshot(&mut self) -> Result<Self::SnapshotReceiver, io::Error>;
}
