//! An in-process network: each node has a flume inbox, and each RPC carries the oneshot sender
//! of its reply, so every RPC and every reply crosses threads. Both go through a [`Wire`], which
//! can delay them.
//!
//! Log replication streams: `stream_append()` passes the leader's AppendEntries requests to the
//! follower's `Raft::stream_append()` as they come, as a streaming transport would, so several are
//! in flight. With `--sequential` it uses Openraft's default, `stream_append_sequential()`, which
//! sends one request and waits for its reply before it sends the next.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use futures::Stream;
use futures::StreamExt;
use futures::channel::oneshot;
use openraft::AsyncRuntime;
use openraft::BasicNode;
use openraft::OptionalSend;
use openraft::base::BoxFuture;
use openraft::base::BoxStream;
use openraft::errors::RPCError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::stream_append_sequential;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft_rt_compio::CompioRuntime;

use crate::type_config::Raft;
use crate::type_config::Snapshot;
use crate::type_config::SnapshotData;
use crate::type_config::TypeConfig;
use crate::type_config::Vote;
use crate::wire::Wire;

/// A request to a node's inbox. A reply carries a failure as text, so that it can cross threads.
pub enum Rpc {
    Append(
        AppendEntriesRequest<TypeConfig>,
        oneshot::Sender<Result<AppendResult<TypeConfig>, String>>,
    ),
    Vote(
        VoteRequest<TypeConfig>,
        oneshot::Sender<Result<VoteResponse<TypeConfig>, String>>,
    ),
    /// Pass `requests` to `Raft::stream_append()` and send each of its results into `responses`.
    Stream {
        requests: flume::Receiver<AppendEntriesRequest<TypeConfig>>,
        responses: flume::Sender<Result<AppendResult<TypeConfig>, String>>,
    },
    /// Stop serving the inbox.
    Shutdown,
}

/// The inboxes of every node, by node id, the wire that RPCs travel through, and whether log
/// replication sends one AppendEntries at a time.
#[derive(Clone)]
pub struct Router {
    pub inboxes: Arc<BTreeMap<u64, flume::Sender<Rpc>>>,
    pub wire: Wire,
    pub sequential: bool,
}

/// A connection to one node's inbox.
pub struct Connection {
    inbox: flume::Sender<Rpc>,
    wire: Wire,
    sequential: bool,
}

impl Connection {
    /// Send `rpc` through the wire. If the inbox is closed, the reply sender in `rpc` is dropped,
    /// and the caller sees that no reply arrived.
    fn send(&self, rpc: Rpc) {
        let inbox = self.inbox.clone();
        self.wire.send(move || {
            let _ = inbox.send(rpc);
        });
    }
}

fn unreachable(msg: impl ToString) -> Unreachable<TypeConfig> {
    Unreachable::from_string(msg)
}

impl RaftNetworkFactory<TypeConfig> for Router {
    type Network = Connection;

    async fn new_client(&mut self, target: u64, _node: &BasicNode) -> Self::Network {
        Connection {
            inbox: self.inboxes[&target].clone(),
            wire: self.wire.clone(),
            sequential: self.sequential,
        }
    }
}

impl RaftNetworkV2<TypeConfig> for Connection {
    type SnapshotData = SnapshotData;

    /// Open a stream to the follower: a task sends each request of `input` through the wire as it
    /// comes, and the follower answers each one through the wire as it handles it, in order. With
    /// `sequential`, send them one at a time through `append_entries()` instead.
    ///
    /// The task ends when `input` ends, which Openraft also makes it do when it drops the
    /// returned stream. The follower's stream then ends, and so does the returned one.
    ///
    /// A closed inbox, or a follower stream that ends before `input` does, is an `Unreachable`
    /// error, as a closed connection would be. Log replication takes a stream that just ends as a
    /// finished session and opens the next one at once, so a follower that has shut down would
    /// otherwise make the leader open streams in a loop, without a backoff, until it runs out of
    /// memory.
    fn stream_append<'s, S>(
        &'s mut self,
        input: S,
        option: RPCOption,
    ) -> BoxFuture<
        's,
        Result<BoxStream<'s, Result<AppendResult<TypeConfig>, RPCError<TypeConfig>>>, RPCError<TypeConfig>>,
    >
    where
        S: Stream<Item = AppendEntriesRequest<TypeConfig>> + OptionalSend + Unpin + 'static,
    {
        if self.inbox.is_disconnected() {
            return Box::pin(async { Err(RPCError::Unreachable(unreachable("the inbox is closed"))) });
        }
        if self.sequential {
            return stream_append_sequential(self, input, option);
        }

        let (requests_tx, requests) = flume::unbounded();
        let (responses, responses_rx) = flume::unbounded();
        self.send(Rpc::Stream { requests, responses });

        let input_ended = Arc::new(AtomicBool::new(false));
        let wire = self.wire.clone();
        let ended = input_ended.clone();
        // Dropping the handle detaches the task.
        let _forward = CompioRuntime::spawn(async move {
            let mut input = input;
            while let Some(request) = input.next().await {
                let requests_tx = requests_tx.clone();
                wire.send(move || {
                    let _ = requests_tx.send(request);
                });
            }
            // Set before `requests_tx` drops, so the follower's stream ends after this. That order
            // makes the load below see the store, so `Relaxed` suffices.
            ended.store(true, Ordering::Relaxed);
        });

        let results = futures::stream::unfold(Some(responses_rx.into_stream()), move |replies| {
            let input_ended = input_ended.clone();
            async move {
                let mut replies = replies?;
                match replies.next().await {
                    Some(reply) => Some((reply.map_err(|e| RPCError::Unreachable(unreachable(e))), Some(replies))),
                    None if input_ended.load(Ordering::Relaxed) => None,
                    None => Some((
                        Err(RPCError::Unreachable(unreachable(
                            "the follower ended the stream first",
                        ))),
                        None,
                    )),
                }
            }
        });
        let results: BoxStream<'s, _> = Box::pin(results);
        Box::pin(async move { Ok(results) })
    }

    /// Required by `RaftNetworkV2`; replication and heartbeats go through `stream_append()`.
    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        let (tx, rx) = oneshot::channel();
        self.send(Rpc::Append(rpc, tx));
        let reply = rx.await.map_err(|_| unreachable("no reply arrived"))?;
        reply.map_err(|e| RPCError::Unreachable(unreachable(e)))
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        let (tx, rx) = oneshot::channel();
        self.send(Rpc::Vote(rpc, tx));
        let reply = rx.await.map_err(|_| unreachable("no reply arrived"))?;
        reply.map_err(|e| RPCError::Unreachable(unreachable(e)))
    }

    async fn full_snapshot(
        &mut self,
        _vote: Vote,
        _snapshot: Snapshot,
        _cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        // Snapshots are off, so no node falls behind the leader's purged log.
        Err(StreamingError::Unreachable(unreachable(
            "this benchmark sends no snapshot",
        )))
    }
}

/// Handle the RPCs of `inbox` one at a time, as one connection would, until `Rpc::Shutdown`, and
/// send each reply back through `wire`. A stream runs in a task of its own, beside the inbox.
/// `appends` counts the AppendEntries requests handled, through either path.
pub async fn serve(raft: Raft, inbox: flume::Receiver<Rpc>, wire: Wire, appends: Arc<AtomicU64>) {
    while let Ok(rpc) = inbox.recv_async().await {
        match rpc {
            Rpc::Append(req, tx) => {
                appends.fetch_add(1, Ordering::Relaxed);
                let reply = raft.append_entries(req).await.map_err(|e| e.to_string());
                wire.send(move || {
                    let _ = tx.send(reply);
                });
            }
            Rpc::Vote(req, tx) => {
                let reply = raft.vote(req).await.map_err(|e| e.to_string());
                wire.send(move || {
                    let _ = tx.send(reply);
                });
            }
            Rpc::Stream { requests, responses } => {
                let counted = appends.clone();
                let requests = requests.into_stream().inspect(move |_| {
                    counted.fetch_add(1, Ordering::Relaxed);
                });
                let results = raft.stream_append(requests);
                let wire = wire.clone();
                // Dropping the handle detaches the task; it ends with the leader's requests.
                let _stream = CompioRuntime::spawn(async move {
                    let mut results = std::pin::pin!(results);
                    while let Some(result) = results.next().await {
                        let reply = result.map_err(|e| e.to_string());
                        let responses = responses.clone();
                        wire.send(move || {
                            let _ = responses.send(reply);
                        });
                    }
                });
            }
            Rpc::Shutdown => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures::StreamExt;
    use openraft::AsyncRuntime;
    use openraft::network::RPCOption;
    use openraft::network::v2::RaftNetworkV2;
    use openraft_rt_compio::CompioRuntime;

    use super::Connection;
    use crate::wire::Wire;

    #[test]
    fn a_closed_inbox_is_unreachable() {
        let (inbox, follower) = flume::unbounded();
        drop(follower);
        let mut connection = Connection {
            inbox,
            wire: Wire::direct(),
            sequential: false,
        };
        let mut rt = CompioRuntime::new(1);
        let opened = rt.block_on(async {
            let option = RPCOption::new(Duration::from_secs(1));
            connection.stream_append(futures::stream::empty(), option).await.map(|_| ())
        });
        assert!(opened.is_err(), "a stream to a closed inbox opened");
    }

    #[test]
    fn a_follower_that_ends_the_stream_first_is_unreachable() {
        let (inbox, follower) = flume::unbounded();
        let mut connection = Connection {
            inbox,
            wire: Wire::direct(),
            sequential: false,
        };
        let mut rt = CompioRuntime::new(1);
        let first = rt.block_on(async {
            let option = RPCOption::new(Duration::from_secs(1));
            // The leader's requests never end, and the follower drops the stream at once.
            let mut results = connection.stream_append(futures::stream::pending(), option).await.unwrap();
            drop(follower.recv_async().await.unwrap());
            results.next().await.map(|result| result.is_err())
        });
        assert_eq!(first, Some(true), "the stream ended without an error");
    }
}
