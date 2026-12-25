//! Extension trait for `Raft` to support chunk-based snapshot receiving.
//!
//! This module provides [`ChunkedSnapshotReceiver`], an extension trait that adds
//! chunk-based snapshot receiving via `install_snapshot()` to [`openraft::Raft`].

use openraft::OptionalSend;
use openraft::Raft;
use openraft::RaftTypeConfig;
use openraft::StorageError;
use openraft::async_runtime::Mutex;
use openraft::errors::ErrorSource;
use openraft::errors::Fatal;
use openraft::errors::RaftError;
use openraft::type_config::alias::SnapshotDataOf;
use openraft_macros::since;

use crate::network_v1::InstallSnapshotError;
use crate::network_v1::InstallSnapshotRequest;
use crate::network_v1::InstallSnapshotResponse;
use crate::network_v1::SnapshotMismatch;
use crate::network_v1::SnapshotReceiverFactory;
use crate::network_v1::SnapshotSegmentId;
use crate::network_v1::receiver::Streaming;
use crate::network_v1::receiver::StreamingState;

/// Extension trait for `Raft` to support chunk-based snapshot receiving.
///
/// This trait adds the `install_snapshot()` method for receiving snapshot chunks
/// via the v1 network protocol.
///
/// It is implemented for `Raft<C, SM>` only when the factory's `SnapshotReceiver` is the same type
/// as the state machine's `SnapshotData`: the chunk protocol writes chunks into the receiver and
/// installs that same object as the snapshot.
///
/// On the final `done` chunk, the receiver completes pending writes and rewinds the handle
/// before installation. The v1 wire format has no declared total length or checksum; `done`
/// is the sender's completion signal. Applications needing stronger transfer validation must
/// provide it in their snapshot format or transport while preserving v1 compatibility.
/// The state machine validates contents and metadata before durably publishing the snapshot.
///
/// A transfer is installed with the metadata of its first chunk. Only a chunk that repeats this
/// metadata, transfer id included, continues the transfer; any other chunk starts a new transfer,
/// and must be at offset 0.
///
/// The streaming state is stored via `Raft::extension()` as `StreamingState<C>`.
///
/// # Usage
///
/// ```ignore
/// use openraft_legacy::network_v1::ChunkedSnapshotReceiver;
///
/// let raft = openraft::Raft::new(...).await?;
///
/// // Standard Raft methods
/// raft.client_write(...).await?;
///
/// // Added method for chunked snapshot receiving (via trait)
/// raft.install_snapshot(req).await?;
/// ```
pub trait ChunkedSnapshotReceiver<C>: private::Sealed<C>
where C: RaftTypeConfig
{
    /// Snapshot data used to assemble incoming chunks.
    #[since(
        version = "0.10.0",
        change = "moved SnapshotData from RaftTypeConfig to ChunkedSnapshotReceiver"
    )]
    type SnapshotData: OptionalSend + 'static;

    /// Receive a snapshot chunk and assemble it into a complete snapshot.
    ///
    /// This method should be called from your RPC handler when receiving an
    /// `InstallSnapshotRequest`. It handles:
    ///
    /// 1. Getting or creating the streaming state via `Raft::extension()`
    /// 2. Receiving chunks via `Streaming::receive_chunk()`
    /// 3. When all chunks are received, calling `Raft::install_full_snapshot()`
    ///
    /// # Returns
    ///
    /// - `Ok(response)` for the final `done` chunk: the response that
    ///   `Raft::install_full_snapshot()` returned, whose vote tells the sender whether a higher
    ///   vote rejected the snapshot
    /// - `Ok(response)` with RaftCore's current vote for any other chunk
    /// - `Err(RaftError::APIError(InstallSnapshotError::SnapshotMismatch(...)))` if a chunk does
    ///   not continue the bytes received so far: a new transfer, or a chunk that changes the
    ///   snapshot metadata of its transfer, that does not start at offset 0, a chunk that starts
    ///   past the received bytes, or a final chunk that ends before them
    /// - `Err(RaftError::APIError(InstallSnapshotError::InvalidSnapshotMeta(...)))` if the
    ///   completed transfer has a non-default membership without a log ID
    /// - `Err(RaftError::Fatal(...))` on fatal errors
    fn install_snapshot(
        &self,
        req: InstallSnapshotRequest<C>,
    ) -> impl Future<Output = Result<InstallSnapshotResponse<C>, RaftError<C, InstallSnapshotError>>>;
}

impl<C, SM> ChunkedSnapshotReceiver<C> for Raft<C, SM>
where
    C: RaftTypeConfig,
    SM: SnapshotReceiverFactory<C, SnapshotReceiver = SnapshotDataOf<C, SM>>,
    SnapshotDataOf<C, SM>: tokio::io::AsyncWrite + tokio::io::AsyncSeek + Unpin,
{
    type SnapshotData = SnapshotDataOf<C, SM>;

    async fn install_snapshot(
        &self,
        req: InstallSnapshotRequest<C>,
    ) -> Result<InstallSnapshotResponse<C>, RaftError<C, InstallSnapshotError>> {
        let vote = req.vote.clone();
        let snapshot_id = req.meta.snapshot_id.clone();
        let done = req.done;

        tracing::info!(
            snapshot_id = display(&snapshot_id),
            offset = req.offset,
            done,
            "ChunkedSnapshotReceiver::install_snapshot"
        );

        // Get or create streaming state via extension()
        let state: StreamingState<C, Self::SnapshotData> = self.extension();
        let mut streaming = state.streaming.lock().await;

        // A chunk continues the ongoing transfer only if it repeats the metadata of the transfer's
        // first chunk, its id included: the finished snapshot is installed with that metadata, so
        // every byte must belong to it.
        let continues = streaming.as_ref().is_some_and(|s| s.meta() == &req.meta);

        if !continues {
            // A new transfer must start at offset 0
            if req.offset != 0 {
                let mismatch = InstallSnapshotError::SnapshotMismatch(SnapshotMismatch {
                    expect: SnapshotSegmentId {
                        id: snapshot_id.clone(),
                        offset: 0,
                    },
                    got: SnapshotSegmentId {
                        id: snapshot_id.clone(),
                        offset: req.offset,
                    },
                });
                return Err(RaftError::APIError(mismatch));
            }

            // Initialize new streaming state
            let snapshot_data = self
                .with_state_machine(|sm| Box::pin(async move { sm.begin_receiving_snapshot().await }))
                .await
                .map_err(RaftError::Fatal)?
                .map_err(|e| {
                    RaftError::Fatal(Fatal::from(StorageError::write_snapshot(
                        None,
                        C::ErrorSource::from_error(&e),
                    )))
                })?;

            *streaming = Some(Streaming::new(req.meta.clone(), snapshot_data));
        }

        // Write the chunk
        streaming.as_mut().unwrap().receive_chunk(&req).await?;

        tracing::info!("Received snapshot chunk");

        // If done, finalize the snapshot
        if done {
            let streaming = streaming.take().unwrap();
            let snapshot = streaming.finish(&req).await?;

            tracing::info!(snapshot_meta = debug(&snapshot.meta), "Finished streaming snapshot");

            let resp = self.install_full_snapshot(vote, snapshot).await.map_err(RaftError::Fatal)?;

            // Return the installation's own response: metrics are published later, so they can
            // still hold an older vote and hide a rejection by a higher vote.
            return Ok(resp.into());
        }

        let my_vote = self.with_raft_state(|state| state.vote_ref().clone()).await?;

        Ok(InstallSnapshotResponse { vote: my_vote })
    }
}

mod private {
    use openraft::Raft;
    use openraft::RaftTypeConfig;
    use openraft::storage::RaftStateMachine;

    pub trait Sealed<C: RaftTypeConfig> {}

    impl<C, SM> Sealed<C> for Raft<C, SM>
    where
        C: RaftTypeConfig,
        SM: RaftStateMachine<C>,
    {
    }
}

#[cfg(test)]
mod file_receiver_test;
