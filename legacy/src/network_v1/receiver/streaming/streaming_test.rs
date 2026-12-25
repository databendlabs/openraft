use std::collections::BTreeSet;
use std::io;
use std::io::Cursor;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

use futures::FutureExt;
use openraft::Membership;
use openraft::StoredMembership;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::SnapshotMetaOf;
use openraft::type_config::alias::VoteOf;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncSeek;
use tokio::io::AsyncWrite;

use super::*;
use crate::network_v1::SnapshotMeta;

openraft::declare_raft_types!(TestConfig);

const TRANSFER: &str = "transfer";

/// The metadata that every chunk of the transfer `TRANSFER` carries.
fn transfer_meta() -> SnapshotMeta<TestConfig> {
    SnapshotMeta::new(SnapshotMetaOf::<TestConfig>::default(), TRANSFER.to_string())
}

/// A chunk of the transfer `TRANSFER`.
fn chunk(offset: u64, data: &str, done: bool) -> InstallSnapshotRequest<TestConfig> {
    InstallSnapshotRequest {
        vote: VoteOf::<TestConfig>::new(1, 1),
        meta: transfer_meta(),
        offset,
        data: data.as_bytes().to_vec(),
        done,
    }
}

/// The mismatch that rejects the chunk at offset `got` of `TRANSFER` and expects offset `expect`.
fn mismatch(expect: u64, got: u64) -> RaftError<TestConfig, InstallSnapshotError> {
    RaftError::APIError(InstallSnapshotError::SnapshotMismatch(SnapshotMismatch {
        expect: (TRANSFER, expect).into(),
        got: (TRANSFER, got).into(),
    }))
}

/// An in-memory snapshot writer that accepts `budget` more bytes, then stalls every write.
///
/// A stalled write returns `Pending` and never wakes the task, like a slow disk whose caller stops
/// waiting.
struct StallingWriter {
    inner: Cursor<Vec<u8>>,
    budget: usize,
}

impl AsyncWrite for StallingWriter {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        if self.budget == 0 {
            return Poll::Pending;
        }
        let n = buf.len().min(self.budget);
        self.budget -= n;
        Pin::new(&mut self.inner).poll_write(cx, &buf[..n])
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl AsyncSeek for StallingWriter {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        Pin::new(&mut self.inner).start_seek(position)
    }

    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Pin::new(&mut self.inner).poll_complete(cx)
    }
}

#[test]
fn received_file_reads_from_the_beginning() {
    TestConfig::run(async {
        let file = tempfile::tempfile().unwrap();
        let file = tokio::fs::File::from_std(file);
        let meta = SnapshotMeta::new(SnapshotMetaOf::<TestConfig>::default(), "transfer".to_string());
        let request = InstallSnapshotRequest::<TestConfig> {
            vote: VoteOf::<TestConfig>::new(1, 1),
            meta,
            offset: 0,
            data: b"complete snapshot".to_vec(),
            done: true,
        };
        let mut streaming = Streaming::<TestConfig, _>::new(request.meta.clone(), file);
        streaming.receive_chunk(&request).await.unwrap();
        let mut installed = streaming.finish(&request).await.unwrap();
        let mut actual = Vec::new();
        installed.snapshot.read_to_end(&mut actual).await.unwrap();
        assert_eq!(actual, request.data);
    });
}

#[test]
fn completed_transfer_rejects_membership_without_log_id() {
    TestConfig::run(async {
        let mut req = chunk(0, "complete snapshot", true);
        req.meta.last_membership =
            StoredMembership::new(None, Membership::new_with_defaults(vec![BTreeSet::from([1, 2])], []));
        let mut streaming = Streaming::<TestConfig, _>::new(req.meta.clone(), Cursor::new(Vec::new()));

        tracing::info!(%req.meta.snapshot_id, "reject the completed transfer before snapshot installation");
        {
            assert!(streaming.receive_chunk(&req).await.unwrap());
            let result = streaming.finish(&req).await;
            assert!(matches!(
                result,
                Err(RaftError::APIError(InstallSnapshotError::InvalidSnapshotMeta(_)))
            ));
        }
    });
}

/// Resent chunks, and a restart from offset 0, rewrite the received bytes with the same bytes.
#[test]
fn resent_chunks_keep_the_original_bytes() {
    TestConfig::run(async {
        let mut streaming = Streaming::<TestConfig, _>::new(transfer_meta(), Cursor::new(Vec::new()));

        tracing::info!("send two chunks, resend the first, then restart from offset 0");
        for req in [
            chunk(0, "first ", false),
            chunk(6, "second ", false),
            chunk(0, "first ", false),
            chunk(0, "first ", false),
            chunk(6, "second ", false),
        ] {
            let done = streaming.receive_chunk(&req).await.unwrap();
            assert!(!done);
        }

        tracing::info!(offset = 13, "the final chunk completes the original bytes");
        {
            let last = chunk(13, "final", true);
            let done = streaming.receive_chunk(&last).await.unwrap();
            assert!(done);
            let installed = streaming.finish(&last).await.unwrap();
            assert_eq!(
                b"first second final".as_slice(),
                installed.snapshot.get_ref().as_slice()
            );
        }
    });
}

/// A receive dropped after a partial write leaves its chunk unreceived: the retry writes the chunk
/// at its own offset, not after the partial write.
#[test]
fn chunk_retried_after_a_cancelled_write_lands_at_its_offset() {
    TestConfig::run(async {
        let writer = StallingWriter {
            inner: Cursor::new(Vec::new()),
            budget: "first sec".len(),
        };
        let mut streaming = Streaming::<TestConfig, _>::new(transfer_meta(), writer);
        let second = chunk(6, "second ", false);

        tracing::info!(
            offset = second.offset,
            "drop the receive of the second chunk after a partial write"
        );
        {
            streaming.receive_chunk(&chunk(0, "first ", false)).await.unwrap();
            let res = streaming.receive_chunk(&second).now_or_never();
            assert!(res.is_none());
            assert_eq!(
                b"first sec".as_slice(),
                streaming.snapshot_data.inner.get_ref().as_slice()
            );
        }

        tracing::info!(offset = second.offset, "the retry overwrites the partial write");
        {
            streaming.snapshot_data.budget = usize::MAX;
            streaming.receive_chunk(&second).await.unwrap();
            let last = chunk(13, "final", true);
            streaming.receive_chunk(&last).await.unwrap();
            let installed = streaming.finish(&last).await.unwrap();
            assert_eq!(
                b"first second final".as_slice(),
                installed.snapshot.inner.get_ref().as_slice()
            );
        }
    });
}

/// A chunk that starts past the received bytes is rejected before it writes, so the transfer can
/// still complete.
#[test]
fn chunk_past_the_received_bytes_is_a_mismatch() {
    TestConfig::run(async {
        let mut streaming = Streaming::<TestConfig, _>::new(transfer_meta(), Cursor::new(Vec::new()));
        streaming.receive_chunk(&chunk(0, "first ", false)).await.unwrap();

        tracing::info!(received = 6, offset = 13, "skip the second chunk");
        {
            let res = streaming.receive_chunk(&chunk(13, "final", true)).await;
            assert_eq!(Err(mismatch(6, 13)), res);
        }

        tracing::info!("the sender restarts from offset 0 and completes the snapshot");
        {
            streaming.receive_chunk(&chunk(0, "first ", false)).await.unwrap();
            streaming.receive_chunk(&chunk(6, "second ", false)).await.unwrap();
            let last = chunk(13, "final", true);
            streaming.receive_chunk(&last).await.unwrap();
            let installed = streaming.finish(&last).await.unwrap();
            assert_eq!(
                b"first second final".as_slice(),
                installed.snapshot.get_ref().as_slice()
            );
        }
    });
}

/// A final chunk that ends before the received bytes leaves bytes past the snapshot's end, so
/// `finish()` rejects the snapshot and asks for a restart.
#[test]
fn final_chunk_ending_before_the_received_bytes_is_a_mismatch() {
    TestConfig::run(async {
        let mut streaming = Streaming::<TestConfig, _>::new(transfer_meta(), Cursor::new(Vec::new()));
        streaming.receive_chunk(&chunk(0, "first ", false)).await.unwrap();
        streaming.receive_chunk(&chunk(6, "second ", false)).await.unwrap();

        let last = chunk(6, "end", true);
        let done = streaming.receive_chunk(&last).await.unwrap();
        assert!(done);
        let res = streaming.finish(&last).await.map(|installed| installed.snapshot.into_inner());
        assert_eq!(Err(mismatch(0, 6)), res);
    });
}
