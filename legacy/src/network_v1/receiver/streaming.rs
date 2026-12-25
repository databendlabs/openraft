//! Streaming state for receiving snapshot chunks.

use std::io::SeekFrom;

use openraft::ErrorSubject;
use openraft::ErrorVerb;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::StorageError;
use openraft::errors::RaftError;
use openraft::type_config::alias::SnapshotOf;
use openraft_macros::since;
use tokio::io::AsyncSeekExt;
use tokio::io::AsyncWriteExt;

use crate::network_v1::InstallSnapshotError;
use crate::network_v1::InstallSnapshotRequest;
use crate::network_v1::SnapshotMeta;
use crate::network_v1::SnapshotMismatch;
use crate::network_v1::SnapshotSegmentId;

/// State for receiving a chunked snapshot from the leader.
///
/// This struct accumulates snapshot chunks as they arrive and assembles them
/// into a complete snapshot. Once all chunks are received, the snapshot data
/// can be extracted and installed into the Raft state machine.
#[since(version = "0.10.0")]
pub struct Streaming<C, SD>
where
    C: RaftTypeConfig,
    SD: OptionalSend + 'static,
{
    /// The length of the snapshot prefix received without a gap.
    ///
    /// Every byte before it belongs to a chunk that `receive_chunk()` wrote in full.
    received: u64,

    /// The position of the writer, or `None` while it is unknown.
    ///
    /// A seek or write can move the writer and then fail or be cancelled, so it is `None` from the
    /// start of each one until the write of the chunk succeeds.
    position: Option<u64>,

    /// The metadata of the first chunk: the transfer id and the snapshot's Raft metadata.
    ///
    /// The finished snapshot is installed with this metadata.
    meta: SnapshotMeta<C>,

    /// A handle to the snapshot writer.
    snapshot_data: SD,
}

impl<C, SD> Streaming<C, SD>
where
    C: RaftTypeConfig,
    SD: OptionalSend + 'static,
{
    /// Start a transfer with the metadata of its first chunk.
    #[since(version = "0.10.0")]
    pub fn new(meta: SnapshotMeta<C>, snapshot_data: SD) -> Self {
        Self {
            received: 0,
            position: Some(0),
            meta,
            snapshot_data,
        }
    }

    /// The metadata recorded from the first chunk of this transfer.
    pub fn meta(&self) -> &SnapshotMeta<C> {
        &self.meta
    }
}

impl<C, SD> Streaming<C, SD>
where
    C: RaftTypeConfig,
    SD: tokio::io::AsyncWrite + tokio::io::AsyncSeek + Unpin + OptionalSend + 'static,
{
    /// Complete writes and return the snapshot: the Raft metadata of the first chunk, and a
    /// handle positioned at the start of the received bytes.
    ///
    /// `req` is the final chunk, which `receive_chunk()` has written, and its end is the snapshot
    /// length. If bytes were received past that end, the handle holds more than the snapshot: the
    /// snapshot is rejected with a [`SnapshotMismatch`] that expects offset 0, and since this call
    /// consumes the partial snapshot, the sender's restart begins a new one.
    pub(crate) async fn finish(
        mut self,
        req: &InstallSnapshotRequest<C>,
    ) -> Result<SnapshotOf<C, SD>, RaftError<C, InstallSnapshotError>> {
        let len = req.offset + req.data.len() as u64;
        if len != self.received {
            return Err(self.mismatch(0, req.offset));
        }

        let meta = self.meta.into_meta().map_err(RaftError::APIError)?;
        let signature = meta.signature();
        let snapshot_error =
            |verb, error| StorageError::from_io_error(ErrorSubject::Snapshot(Some(signature.clone())), verb, error);
        self.snapshot_data.shutdown().await.map_err(|error| snapshot_error(ErrorVerb::Write, error))?;
        self.snapshot_data.rewind().await.map_err(|error| snapshot_error(ErrorVerb::Seek, error))?;
        Ok(SnapshotOf::<C, SD> {
            meta,
            snapshot: self.snapshot_data,
        })
    }

    /// Receive a single chunk of snapshot data.
    ///
    /// Writes the chunk data to the snapshot at the specified offset.
    /// Returns `true` if this was the final chunk.
    ///
    /// A chunk may start anywhere within the bytes received so far: the sender resends a chunk
    /// whose reply it did not get, and restarts at offset 0 after a mismatch, with the same bytes
    /// each time. A chunk that starts past them would leave a gap, so it is rejected with a
    /// [`SnapshotMismatch`] that expects the end of the received bytes.
    ///
    /// If the seek or the write fails, or this call is cancelled, the chunk is not received, and a
    /// retry seeks to its offset and writes it again.
    pub async fn receive_chunk(
        &mut self,
        req: &InstallSnapshotRequest<C>,
    ) -> Result<bool, RaftError<C, InstallSnapshotError>> {
        if req.offset > self.received {
            return Err(self.mismatch(self.received, req.offset));
        }

        let snapshot_error =
            |verb, error| StorageError::from_io_error(ErrorSubject::Snapshot(Some(req.meta.signature())), verb, error);

        // A failed or cancelled seek or write leaves the position unknown.
        let position = self.position.take();

        if position != Some(req.offset) {
            self.snapshot_data
                .seek(SeekFrom::Start(req.offset))
                .await
                .map_err(|error| snapshot_error(ErrorVerb::Seek, error))?;
        }

        self.snapshot_data
            .write_all(&req.data)
            .await
            .map_err(|error| snapshot_error(ErrorVerb::Write, error))?;

        // No overflow: `req.offset` is at most `self.received`, a length already written.
        let end = req.offset + req.data.len() as u64;
        self.position = Some(end);
        self.received = self.received.max(end);

        Ok(req.done)
    }

    /// Build the error that rejects the chunk at offset `got` and asks for the one at `expect`.
    fn mismatch(&self, expect: u64, got: u64) -> RaftError<C, InstallSnapshotError> {
        RaftError::APIError(InstallSnapshotError::SnapshotMismatch(SnapshotMismatch {
            expect: SnapshotSegmentId {
                id: self.meta.snapshot_id.clone(),
                offset: expect,
            },
            got: SnapshotSegmentId {
                id: self.meta.snapshot_id.clone(),
                offset: got,
            },
        }))
    }
}

#[cfg(test)]
mod streaming_test;
