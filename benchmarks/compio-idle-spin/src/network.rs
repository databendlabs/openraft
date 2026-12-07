//! An in-process network: each node has a flume inbox, and each RPC carries the oneshot sender
//! of its reply, so every RPC and every reply crosses threads. Both go through a [`Wire`], which
//! can delay them.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;

use futures::channel::oneshot;
use openraft::BasicNode;
use openraft::OptionalSend;
use openraft::errors::RPCError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;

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
    /// Stop serving the inbox.
    Shutdown,
}

/// The inboxes of every node, by node id, and the wire that RPCs travel through.
#[derive(Clone)]
pub struct Router {
    pub inboxes: Arc<BTreeMap<u64, flume::Sender<Rpc>>>,
    pub wire: Wire,
}

/// A connection to one node's inbox.
pub struct Connection {
    inbox: flume::Sender<Rpc>,
    wire: Wire,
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
        }
    }
}

impl RaftNetworkV2<TypeConfig> for Connection {
    type SnapshotData = SnapshotData;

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
/// send each reply back through `wire`.
pub async fn serve(raft: Raft, inbox: flume::Receiver<Rpc>, wire: Wire) {
    while let Ok(rpc) = inbox.recv_async().await {
        match rpc {
            Rpc::Append(req, tx) => {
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
            Rpc::Shutdown => break,
        }
    }
}
