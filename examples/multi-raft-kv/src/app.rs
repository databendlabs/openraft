use std::collections::BTreeMap;

use futures::StreamExt;
use futures::channel::mpsc;
use openraft::type_config::TypeConfigExt;

use crate::GroupId;
use crate::NodeId;
use crate::StateMachineStore;
use crate::TypeConfig;
use crate::api;
use crate::append_batcher::AppendBatcher;
use crate::encode;
use crate::router::NodeMessage;
use crate::router::NodeRx;
use crate::router::NodeTx;
use crate::router::Router;
use crate::typ;

/// A Node manages multiple Raft groups on the same physical node.
///
/// All groups share ONE connection to this node.
/// The Node dispatches incoming messages to the correct group based on group_id.
pub struct Node {
    pub node_id: NodeId,
    pub groups: BTreeMap<GroupId, GroupApp>,
    pub rx: NodeRx,
    pub router: Router,
    /// Sends the empty AppendEntries requests of this node's groups, mostly heartbeats, in
    /// batches.
    pub batcher: AppendBatcher,
}

impl Node {
    pub fn new(node_id: NodeId, router: Router) -> (Self, NodeTx) {
        let (tx, rx) = mpsc::channel(1024);

        // Register this node's shared connection
        router.register_node(node_id, tx.clone());

        let node = Self {
            node_id,
            groups: BTreeMap::new(),
            rx,
            batcher: AppendBatcher::spawn(router.clone()),
            router,
        };

        (node, tx)
    }

    /// Add a Raft group to this node.
    pub fn add_group(&mut self, group_id: GroupId, raft: crate::Raft, state_machine: StateMachineStore) {
        let app = GroupApp {
            node_id: self.node_id,
            group_id: group_id.clone(),
            raft,
            state_machine,
        };
        self.groups.insert(group_id, app);
    }

    /// Get a Raft instance by group_id.
    pub fn get_raft(&self, group_id: &GroupId) -> Option<&crate::Raft> {
        self.groups.get(group_id).map(|g| &g.raft)
    }

    /// Run the node message dispatcher.
    /// Routes incoming messages to the correct group based on group_id.
    ///
    /// It handles one message at a time, in arrival order, so that each group submits its
    /// AppendEntries requests in the order they arrive. A request whose reply waits for other
    /// nodes is the exception, because those nodes may need this inbox before they can answer:
    ///
    /// - A client write or read, an add-learner, or a membership change waits for other nodes of
    ///   its group. Awaited here, it stops this node from receiving the requests of its other
    ///   groups. Two nodes can then each wait on such a request while their inboxes hold the
    ///   entries that the other one waits for.
    /// - On the designated successor, a transfer-leader request waits for log entries that may
    ///   arrive through this same inbox after the request.
    ///
    /// Each of these requests runs in a task of its own, with a clone of the group's handles, and
    /// sends its reply through its own `response_tx`. These requests reach Raft in no fixed order,
    /// so a client that needs an order waits for each reply before it sends the next request.
    pub async fn run(mut self) -> Option<()> {
        loop {
            let msg = self.rx.next().await?;

            let NodeMessage {
                group_id,
                path,
                payload,
                response_tx,
            } = msg;

            // A message without a group is for the node itself.
            let Some(group_id) = group_id else {
                let res = match path.as_str() {
                    "/raft/append-batch" => api::append_batch(&self.groups, payload).await,
                    _ => {
                        tracing::warn!("unknown node path: {}", path);
                        Ok(encode::<Result<(), typ::RaftError>>(Err(typ::RaftError::Fatal(
                            openraft::error::Fatal::Stopped,
                        ))))
                    }
                };
                let _ = response_tx.send(res);
                continue;
            };

            // Find the target group
            let group = match self.groups.get(&group_id) {
                Some(g) => g,
                None => {
                    let _ = response_tx.send(Ok(encode::<Result<(), typ::RaftError>>(Err(typ::RaftError::Fatal(
                        openraft::error::Fatal::Stopped,
                    )))));
                    continue;
                }
            };

            // Dispatch to the group
            let res = match path.as_str() {
                // Application API. A client request waits for other nodes, so run it outside this
                // loop.
                "/app/write" => {
                    let app = group.clone();
                    TypeConfig::spawn(async move {
                        let res = api::write(&app, payload).await;
                        let _ = response_tx.send(res);
                    });
                    continue;
                }
                "/app/read" => {
                    let app = group.clone();
                    TypeConfig::spawn(async move {
                        let res = api::read(&app, payload).await;
                        let _ = response_tx.send(res);
                    });
                    continue;
                }

                // Raft API
                "/raft/append" => api::append(group, payload).await,
                "/raft/snapshot" => api::snapshot(group, payload).await,
                "/raft/vote" => api::vote(group, payload).await,
                "/raft/pre-vote" => api::pre_vote(group, payload).await,
                "/raft/transfer_leader" => {
                    // Its wait may need messages queued behind it, so run it outside this loop.
                    let raft = group.raft.clone();
                    TypeConfig::spawn(async move {
                        let res = api::transfer_leader(&raft, payload).await;
                        let _ = response_tx.send(res);
                    });
                    continue;
                }

                // Management API. Adding a learner waits for it to catch up, and a membership
                // change waits for a quorum, so run them outside this loop.
                "/mng/add-learner" => {
                    let app = group.clone();
                    TypeConfig::spawn(async move {
                        let res = api::add_learner(&app, payload).await;
                        let _ = response_tx.send(res);
                    });
                    continue;
                }
                "/mng/change-membership" => {
                    let app = group.clone();
                    TypeConfig::spawn(async move {
                        let res = api::change_membership(&app, payload).await;
                        let _ = response_tx.send(res);
                    });
                    continue;
                }
                "/mng/init" => Ok(api::init(group).await),
                "/mng/metrics" => Ok(api::metrics(group).await),

                _ => {
                    tracing::warn!("unknown path: {}", path);
                    Ok(encode::<Result<(), typ::RaftError>>(Err(typ::RaftError::Fatal(
                        openraft::error::Fatal::Stopped,
                    ))))
                }
            };

            let _ = response_tx.send(res);
        }
    }
}

/// A single Raft group's application context.
///
/// A clone shares the group's Raft and state machine.
#[derive(Clone)]
pub struct GroupApp {
    pub node_id: NodeId,
    pub group_id: GroupId,
    pub raft: crate::Raft,
    pub state_machine: StateMachineStore,
}
