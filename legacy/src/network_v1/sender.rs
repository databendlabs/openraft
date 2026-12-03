//! Client-side chunk-based snapshot sending.

use std::cmp::Ordering;
use std::future::Future;
use std::io::SeekFrom;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures::FutureExt;
use openraft::ErrorSubject;
use openraft::ErrorVerb;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::ToStorageResult;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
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
    /// cancel. It returns `Ready` if the caller decides to cancel this snapshot transmission.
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
    /// An [`Unreachable`](openraft::errors::Unreachable) error from `install_snapshot()` ends the
    /// transfer and is returned as [`StreamingError::Unreachable`], so that the caller waits for
    /// the delay of [`RaftNetwork::backoff()`] before it sends the snapshot again. Other errors are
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
            snapshot.meta.last_log_id.as_ref().map(|l| l.index()).unwrap_or(0),
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        );
        let meta = SnapshotMeta::new(snapshot.meta.clone(), snapshot_id);

        let subject_verb = || (ErrorSubject::Snapshot(Some(meta.signature())), ErrorVerb::Read);

        let mut offset = 0;
        let end = snapshot.snapshot.seek(SeekFrom::End(0)).await.sto_res(subject_verb)?;

        // Openraft's replication sets the hint from its `Config`; an option that an application
        // builds with `RPCOption::new()` has none.
        let chunk_size = option.snapshot_chunk_size().unwrap_or(DEFAULT_SNAPSHOT_CHUNK_SIZE);

        let mut c = std::pin::pin!(cancel);
        loop {
            // If canceled, return at once
            if let Some(err) = c.as_mut().now_or_never() {
                return Err(err.into());
            }

            // Sleep a short time otherwise in test environment it is a dead-loop that never
            // yields. Because network implementation does not yield.
            C::sleep(Duration::from_millis(1)).await;

            snapshot.snapshot.seek(SeekFrom::Start(offset)).await.sto_res(subject_verb)?;

            let mut buf = Vec::with_capacity(chunk_size);
            while buf.capacity() > buf.len() {
                let n = snapshot.snapshot.read_buf(&mut buf).await.sto_res(subject_verb)?;
                if n == 0 {
                    break;
                }
            }

            let n_read = buf.len();

            let done = (offset + n_read as u64) == end;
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
                            RPCError::RemoteError(remote_err) => match remote_err.source {
                                RaftError::Fatal(_) => {}
                                RaftError::APIError(snapshot_err) => match snapshot_err {
                                    InstallSnapshotError::SnapshotMismatch(mismatch) => {
                                        tracing::warn!(
                                            "snapshot mismatch, reset offset and retry: mismatch: {}",
                                            mismatch
                                        );
                                        offset = 0;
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

            offset += n_read as u64;
        }
    }
}

#[cfg(test)]
mod sender_test;
