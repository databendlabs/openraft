use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io::Cursor;

use openraft::BasicNode;
use openraft::ReadPolicy;
use openraft::async_runtime::WatchReceiver;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;

use crate::GroupId;
use crate::NodeId;
use crate::app::GroupApp;
use crate::append_reply::AppendReply;
use crate::decode;
use crate::encode;
use crate::router::NodeReply;
use crate::typ::*;

/// Write a key-value pair to the group's state machine
pub async fn write(app: &GroupApp, req: String) -> NodeReply {
    let res = app.raft.client_write(decode(&req)?).await;
    Ok(encode(res))
}

/// Read a value from the group's state machine using linearizable read
///
/// When Raft stops before this node applies the read log ID, the reply is the [`Fatal`] error
/// that stopped it, and the state machine is not read.
pub async fn read(app: &GroupApp, req: String) -> NodeReply {
    let key: String = decode(&req)?;

    let ret = app.raft.get_read_linearizer(ReadPolicy::ReadIndex).await;

    let res: Result<types_kv::Response, RaftError<LinearizableReadError>> = match ret {
        Ok(linearizer) => match linearizer.await_ready(&app.raft).await {
            Ok(_) => {
                let value = app.state_machine.get(&key).await;
                Ok(types_kv::Response { value })
            }
            Err(fatal) => Err(RaftError::Fatal(fatal)),
        },
        Err(e) => Err(e),
    };
    Ok(encode(res))
}

// ============================================================================
// Raft Protocol API
// ============================================================================

/// Handle vote request
pub async fn vote(app: &GroupApp, req: String) -> NodeReply {
    let res = app.raft.vote(decode(&req)?).await;
    Ok(encode(res))
}

/// Handle pre-vote request
pub async fn pre_vote(app: &GroupApp, req: String) -> NodeReply {
    let res = app.raft.pre_vote(decode(&req)?).await;
    Ok(encode(res))
}

/// Handle append entries request
pub async fn append(app: &GroupApp, req: String) -> NodeReply {
    let res = app.raft.append_entries(decode(&req)?).await;
    Ok(encode(res.map(AppendReply::from)))
}

/// Handle a batch of AppendEntries requests for several groups of this node.
///
/// The requests run concurrently, and the reply holds their results in request order. The reply
/// waits for every request, so a slow group delays the results of the others in its batch.
pub async fn append_batch(groups: &BTreeMap<GroupId, GroupApp>, req: String) -> NodeReply {
    let requests: Vec<(GroupId, AppendEntriesRequest)> = decode(&req)?;

    let appends = requests.into_iter().map(|(group_id, rpc)| {
        let raft = groups.get(&group_id).map(|group| group.raft.clone());
        async move {
            match raft {
                Some(raft) => raft.append_entries(rpc).await.map(AppendReply::from),
                None => Err(RaftError::Fatal(Fatal::Stopped)),
            }
        }
    });
    let results: Vec<Result<AppendReply<TypeConfig>, RaftError>> = futures::future::join_all(appends).await;

    Ok(encode(Ok::<_, RaftError>(results)))
}

/// Receive a snapshot and install it
pub async fn snapshot(app: &GroupApp, req: String) -> NodeReply {
    // Receive Vec<u8> and wrap with Cursor for SnapshotData
    let (vote, snapshot_meta, snapshot_data): (Vote, SnapshotMeta, Vec<u8>) = decode(&req)?;
    let snapshot = Snapshot {
        meta: snapshot_meta,
        snapshot: Cursor::new(snapshot_data),
    };
    let res = app.raft.install_full_snapshot(vote, snapshot).await.map_err(RaftError::<Infallible>::Fatal);
    Ok(encode(res))
}

/// Handle transfer leader request
pub async fn transfer_leader(raft: &crate::Raft, req: String) -> NodeReply {
    let transfer_req: TransferLeaderRequest<TypeConfig> = decode(&req)?;
    let res: Result<TransferLeaderResponse<TypeConfig>, RaftError> =
        raft.handle_transfer_leader(transfer_req).await.map_err(RaftError::Fatal);
    Ok(encode(res))
}

// ============================================================================
// Management API
// ============================================================================

/// Add a node as **Learner** to this group.
///
/// This should be done before adding a node as a member into the cluster
/// (by calling `change-membership`)
pub async fn add_learner(app: &GroupApp, req: String) -> NodeReply {
    let node_id: NodeId = decode(&req)?;
    let node = BasicNode { addr: "".to_string() };
    let res = app.raft.add_learner(node_id, node, true).await;
    Ok(encode(res))
}

/// Changes specified learners to members, or remove members from this group.
pub async fn change_membership(app: &GroupApp, req: String) -> NodeReply {
    let node_ids: BTreeSet<NodeId> = decode(&req)?;
    let res = app.raft.change_membership(node_ids, false).await;
    Ok(encode(res))
}

/// Initialize a single-node cluster for this group.
pub async fn init(app: &GroupApp) -> String {
    let mut nodes = BTreeMap::new();
    nodes.insert(app.node_id, BasicNode { addr: "".to_string() });
    let res = app.raft.initialize(nodes).await;
    encode(res)
}

/// Get the latest metrics of this Raft group
pub async fn metrics(app: &GroupApp) -> String {
    let metrics = app.raft.metrics().borrow_watched().clone();

    let res: Result<RaftMetrics, Infallible> = Ok(metrics);
    encode(res)
}
