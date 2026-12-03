use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;

use futures::SinkExt;
use futures::channel::mpsc;
use futures::channel::oneshot;
use openraft::error::Unreachable;

use crate::GroupId;
use crate::NodeId;
use crate::TypeConfig;
use crate::decode;
use crate::encode;
use crate::typ::RaftError;

pub type NodeTx = mpsc::Sender<NodeMessage>;
pub type NodeRx = mpsc::Receiver<NodeMessage>;

/// The reply to a [`NodeMessage`]: the JSON response of the handler of its path, or the error
/// from decoding its payload as the request type of that path.
///
/// A node that cannot decode a request replies with this error without acting on the request, and
/// goes on with its next message.
pub type NodeReply = Result<String, serde_json::Error>;

#[derive(Debug)]
pub struct RouterError(pub String);

impl fmt::Display for RouterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for RouterError {}

/// Message sent through a node connection, containing group_id for routing.
pub struct NodeMessage {
    /// The group the message is for, or `None` for a message to the node itself, such as a batch
    /// of requests for several groups.
    pub group_id: Option<GroupId>,
    pub path: String,
    pub payload: String,
    pub response_tx: oneshot::Sender<NodeReply>,
}

/// Multi-Raft Router with per-node connection sharing.
#[derive(Clone, Default)]
pub struct Router {
    /// Map from node_id to node connection.
    /// All groups on the same node share this connection.
    pub nodes: Arc<Mutex<BTreeMap<NodeId, NodeTx>>>,
}

impl Router {
    pub fn new() -> Self {
        Self {
            nodes: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Register a node connection. All groups on this node will use this connection.
    pub fn register_node(&self, node_id: NodeId, tx: NodeTx) {
        let mut nodes = self.nodes.lock().unwrap();
        nodes.insert(node_id, tx);
    }

    /// Unregister a node connection.
    pub fn unregister_node(&self, node_id: NodeId) -> Option<NodeTx> {
        let mut nodes = self.nodes.lock().unwrap();
        nodes.remove(&node_id)
    }

    /// Send a request to a specific (node, group).
    ///
    /// A `req` that the node cannot decode as the request type of `path`, or a reply that does not
    /// decode as `Result<Resp, RaftError>`, returns an [`Unreachable`] error that names `path`.
    pub async fn send<Req, Resp>(
        &self,
        to_node: NodeId,
        to_group: &GroupId,
        path: &str,
        req: Req,
    ) -> Result<Resp, Unreachable<TypeConfig>>
    where
        Req: serde::Serialize,
        Result<Resp, RaftError>: serde::de::DeserializeOwned,
    {
        self.call(to_node, Some(to_group.clone()), path, req).await
    }

    /// Send a request to a node itself, rather than to one of its groups.
    pub async fn send_to_node<Req, Resp>(
        &self,
        to_node: NodeId,
        path: &str,
        req: Req,
    ) -> Result<Resp, Unreachable<TypeConfig>>
    where
        Req: serde::Serialize,
        Result<Resp, RaftError>: serde::de::DeserializeOwned,
    {
        self.call(to_node, None, path, req).await
    }

    async fn call<Req, Resp>(
        &self,
        to_node: NodeId,
        group_id: Option<GroupId>,
        path: &str,
        req: Req,
    ) -> Result<Resp, Unreachable<TypeConfig>>
    where
        Req: serde::Serialize,
        Result<Resp, RaftError>: serde::de::DeserializeOwned,
    {
        let (resp_tx, resp_rx) = oneshot::channel();

        let encoded_req = encode(&req);
        tracing::debug!(
            "send to: node={}, group={:?}, path={}, req={}",
            to_node,
            group_id,
            path,
            encoded_req
        );

        // Clone the sender and release the lock before async send
        let mut tx = {
            let nodes = self.nodes.lock().unwrap();
            nodes
                .get(&to_node)
                .ok_or_else(|| Unreachable::new(&RouterError(format!("node {} not connected", to_node))))?
                .clone()
        };

        let msg = NodeMessage {
            group_id: group_id.clone(),
            path: path.to_string(),
            payload: encoded_req,
            response_tx: resp_tx,
        };

        tx.send(msg).await.map_err(|e| Unreachable::new(&RouterError(e.to_string())))?;

        let reply = resp_rx.await.map_err(|e| Unreachable::new(&RouterError(e.to_string())))?;
        let resp_str = reply.map_err(|e| {
            Unreachable::new(&RouterError(format!(
                "node {} cannot decode the {} request: {}",
                to_node, path, e
            )))
        })?;
        tracing::debug!(
            "resp from: node={}, group={:?}, path={}, resp={}",
            to_node,
            group_id,
            path,
            resp_str
        );

        let res = decode::<Result<Resp, RaftError>>(&resp_str).map_err(|e| {
            Unreachable::new(&RouterError(format!(
                "cannot decode the {} reply from node {}: {}",
                path, to_node, e
            )))
        })?;
        res.map_err(|e| Unreachable::new(&RouterError(e.to_string())))
    }

    pub fn has_node(&self, node_id: NodeId) -> bool {
        let nodes = self.nodes.lock().unwrap();
        nodes.contains_key(&node_id)
    }
}
