//! Client-side chunk-based snapshot sending.

use std::cmp::Ordering;
use std::future::Future;
use std::io;
use std::io::SeekFrom;
use std::pin::Pin;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures::FutureExt;
use futures::future;
use futures::future::Either;
use openraft::ErrorSubject;
use openraft::ErrorVerb;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::ToStorageResult;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::raft::SnapshotResponse;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::VoteOf;
use openraft::vote::RaftVote;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncSeekExt;

use crate::network_v1::InstallSnapshotError;
use crate::network_v1::InstallSnapshotRequest;
use crate::network_v1::RaftNetwork;
use crate::network_v1::SnapshotMeta;

/// The chunk size, in bytes, of a transfer whose [`RPCOption`] has no chunk size hint: the
/// default of [`Config::snapshot_max_chunk_size`].
///
/// [`Config::snapshot_max_chunk_size`]: openraft::Config::snapshot_max_chunk_size
const DEFAULT_SNAPSHOT_CHUNK_SIZE: usize = 3 * 1024 * 1024;

/// Sends snapshots in chunks via `RaftNetwork::install_snapshot()`.
///
/// This is the client-side (Leader) component for chunk-based snapshot transport.
/// It splits a snapshot into chunks and sends them incrementally to a follower.
pub struct Sender<C, SD>(std::marker::PhantomData<(C, fn() -> SD)>)
where
    C: RaftTypeConfig,
    SD: OptionalSend + 'static;

impl<C, SD> Sender<C, SD>
where
    C: RaftTypeConfig,
    SD: tokio::io::AsyncRead + tokio::io::AsyncSeek + Unpin + OptionalSend + 'static,
{
    /// Send a snapshot to a target node via `Net`.
    ///
    /// This function provides a default implementation for `RaftNetworkV2::full_snapshot()`
    /// using `RaftNetwork::install_snapshot()`.
    ///
    /// The argument `vote` is the leader's (the caller's) vote,
    /// which is used to check if the leader is still valid by a follower.
    ///
    /// `cancel` is a future that is polled by this function to check if the caller decides to
    /// cancel. It returns `Ready` if the caller decides to cancel this snapshot transmission. It is
    /// polled before each chunk, and also while a read or seek of the snapshot data waits, so that
    /// a stalled snapshot source does not hold off the cancellation.
    ///
    /// The snapshot data is the bytes before the end position that a seek to `SeekFrom::End(0)`
    /// returns; an empty snapshot is sent as one empty final chunk. A source that ends before that
    /// position fails the transfer with [`StreamingError::StorageError`], as does a failed read or
    /// seek.
    ///
    /// Each chunk holds at most `option.snapshot_chunk_size()` bytes. An option without this hint,
    /// such as one built by [`RPCOption::new()`], sends chunks of 3 MiB, the default of
    /// [`Config::snapshot_max_chunk_size`](openraft::Config::snapshot_max_chunk_size).
    ///
    /// A response whose vote is greater than `vote` ends the transfer and is returned, so that the
    /// caller reports the higher vote. Any other response acknowledges only the chunk it answers,
    /// even with the lower vote of a receiver that has not yet seen this leader: only the response
    /// to the final chunk completes the transfer.
    ///
    /// An [`Unreachable`] error from `install_snapshot()` ends the transfer and is returned as
    /// [`StreamingError::Unreachable`], so that the caller waits for the delay of
    /// [`RaftNetwork::backoff()`] before it sends the snapshot again. So does a
    /// [`RaftError::Fatal`] error of the target, which has stopped and installs nothing until it
    /// restarts: the returned `Unreachable` keeps the target's error as its cause. Other errors are
    /// retried within this call: a snapshot mismatch restarts from the first chunk, and any other
    /// error resends the same chunk.
    pub async fn send_snapshot<Net>(
        net: &mut Net,
        vote: VoteOf<C>,
        mut snapshot: SnapshotOf<C, SD>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<C>, StreamingError<C>>
    where
        Net: RaftNetwork<C> + ?Sized,
    {
        // One id per transfer session: a retransmitted snapshot must not be mistaken for a
        // continuation of an earlier aborted transfer.
        let snapshot_id = format!(
            "{}-{}-{}",
            snapshot.meta.last_log_id().map(|l| l.index()).unwrap_or(0),
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        );
        let meta = SnapshotMeta::new(snapshot.meta.clone(), snapshot_id);

        let subject_verb = || (ErrorSubject::Snapshot(Some(meta.signature())), ErrorVerb::Read);

        let mut c = std::pin::pin!(cancel);

        let mut offset = 0;
        let end = or_cancel(c.as_mut(), snapshot.snapshot.seek(SeekFrom::End(0))).await?.sto_res(subject_verb)?;

        // Openraft's replication sets the hint from its `Config`; an option that an application
        // builds with `RPCOption::new()` has none.
        let chunk_size = option.snapshot_chunk_size().unwrap_or(DEFAULT_SNAPSHOT_CHUNK_SIZE);

        loop {
            // If canceled, return at once
            if let Some(err) = c.as_mut().now_or_never() {
                return Err(err.into());
            }

            // Sleep a short time otherwise in test environment it is a dead-loop that never
            // yields. Because network implementation does not yield.
            C::sleep(Duration::from_millis(1)).await;

            // `offset` never passes `end`: a chunk advances it by at most the bytes that remain.
            // These may not fit in `usize` on a 32-bit target, and then a full chunk is read.
            let remaining = end - offset;
            let chunk_len = usize::try_from(remaining).map_or(chunk_size, |remaining| remaining.min(chunk_size));
            let done = chunk_len as u64 == remaining;

            let read = Self::read_chunk(&mut snapshot.snapshot, offset, chunk_len, end);
            let buf = or_cancel(c.as_mut(), read).await?.sto_res(subject_verb)?;

            let req = InstallSnapshotRequest {
                vote: vote.clone(),
                meta: meta.clone(),
                offset,
                data: buf,
                done,
            };

            // Send the RPC over to the target.
            tracing::debug!(
                "sending snapshot chunk: snapshot_size: {}, offset: {}, end: {}, done: {}",
                req.data.len(),
                req.offset,
                end,
                req.done
            );

            #[allow(deprecated)]
            let res = C::timeout(option.hard_ttl(), net.install_snapshot(req, option.clone())).await;

            let resp = match res {
                Ok(outer_res) => match outer_res {
                    Ok(res) => res,
                    Err(err) => {
                        let err: RPCError<C, RaftError<C, InstallSnapshotError>> = err;

                        tracing::warn!("failed to send InstallSnapshot RPC: {}", err);

                        match err {
                            RPCError::Timeout(_) => {}
                            // Return it so that the caller retries after the delay of
                            // `RaftNetwork::backoff()`: the next transfer starts over with a new
                            // snapshot id.
                            RPCError::Unreachable(unreachable) => return Err(unreachable.into()),
                            RPCError::Network(_) => {}
                            RPCError::RemoteError(remote_err) => match &remote_err.source {
                                // The target has stopped, so resending the chunk cannot finish
                                // this transfer: return it as `Unreachable`, as
                                // `DecomposeResult` does, so that the caller backs off.
                                RaftError::Fatal(_) => return Err(Unreachable::new(&remote_err).into()),
                                RaftError::APIError(snapshot_err) => match snapshot_err {
                                    InstallSnapshotError::SnapshotMismatch(mismatch) => {
                                        tracing::warn!(
                                            "snapshot mismatch, reset offset and retry: mismatch: {}",
                                            mismatch
                                        );
                                        offset = 0;
                                    }
                                    InstallSnapshotError::InvalidSnapshotMeta(_) => {
                                        return Err(Unreachable::new(&remote_err).into());
                                    }
                                },
                            },
                        }
                        continue;
                    }
                },
                Err(err) => {
                    tracing::warn!("timeout sending InstallSnapshot RPC: {}", err);
                    continue;
                }
            };

            // A greater vote rejects this leader: end the transfer, and the caller reports the
            // higher vote.
            //
            // Any other vote acknowledges only this chunk. The receiver checks the vote only when
            // it installs the snapshot on the final chunk, so a receiver that has not yet seen this
            // leader answers the earlier chunks with its own lower vote.
            if RaftVote::partial_cmp(&resp.vote, &vote) == Some(Ordering::Greater) {
                return Ok(SnapshotResponse::new(resp.vote));
            }

            if done {
                return Ok(SnapshotResponse::new(resp.vote));
            }

            offset += chunk_len as u64;
        }
    }

    /// Reads the `len` bytes of `source` that start at `offset`.
    ///
    /// A source that ends before them returns an [`io::ErrorKind::UnexpectedEof`] error, because
    /// it holds less than its end position `end` declares.
    async fn read_chunk(source: &mut SD, offset: u64, len: usize, end: u64) -> io::Result<Vec<u8>> {
        source.seek(SeekFrom::Start(offset)).await?;

        let mut buf = Vec::with_capacity(len);
        let mut source = source.take(len as u64);
        while buf.len() < len {
            if source.read_buf(&mut buf).await? == 0 {
                let at = offset + buf.len() as u64;
                let msg = format!("snapshot data ends at byte {at}, before its end position {end}");
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, msg));
            }
        }
        Ok(buf)
    }
}

/// Runs `io`, a local read or seek of the snapshot data, unless `cancel` becomes ready first.
///
/// Local I/O can wait indefinitely, so it must not delay a cancellation until it completes.
async fn or_cancel<T, Cancel, Io>(cancel: Pin<&mut Cancel>, io: Io) -> Result<T, ReplicationClosed>
where
    Cancel: Future<Output = ReplicationClosed>,
    Io: Future<Output = T>,
{
    match future::select(cancel, std::pin::pin!(io)).await {
        Either::Left((closed, _io)) => Err(closed),
        Either::Right((output, _cancel)) => Ok(output),
    }
}

#[cfg(test)]
mod sender_test;
