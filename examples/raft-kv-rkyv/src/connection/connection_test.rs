use std::future::pending;
use std::future::ready;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use openraft::Config;
use openraft::alias::VoteOf;
use openraft::entry::RaftEntry;
use openraft::errors::RPCError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Timeout;
use openraft::network::RPCOption;
use openraft::network::RPCTypes;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::VoteRequest;
use openraft::vote::RaftLeaderId;

use super::Connection;
use crate::ArchiveBuffer;
use crate::CommittedLeaderId;
use crate::Entry;
use crate::LogId;
use crate::LogStore;
use crate::Payload;
use crate::Raft;
use crate::Snapshot;
use crate::StateMachine;
use crate::TypeConfig;
use crate::network::Network;

/// The node that sends: the leader of the vote in every request.
const SENDER: u64 = 1;

/// The node that every request goes to.
const TARGET: u64 = 2;

fn vote() -> VoteOf<TypeConfig> {
    VoteOf::<TypeConfig>::new_committed(1, SENDER)
}

fn append(entries: Vec<Entry>) -> AppendEntriesRequest<TypeConfig> {
    AppendEntriesRequest {
        vote: vote(),
        prev_log_id: None,
        entries,
        leader_commit: None,
    }
}

async fn new_target() -> anyhow::Result<Raft> {
    let config = Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        ..Config::default()
    };
    let config = Arc::new(config.validate()?);
    Ok(Raft::new(
        TARGET,
        config,
        Network::default(),
        LogStore::default(),
        StateMachine::default(),
    )
    .await?)
}

#[tokio::test]
async fn absent_or_stopped_target_is_unreachable() -> anyhow::Result<()> {
    let network = Network::default();
    let mut connection = Connection {
        network: network.clone(),
        target: TARGET,
    };
    // A long deadline, so that a loaded machine cannot turn these failures into a Timeout.
    let option = RPCOption::new(Duration::from_secs(10));

    tracing::info!(node = TARGET, "vote to a node that no Raft is registered as");
    {
        let err = connection.vote(VoteRequest::new(vote(), None), option.clone()).await.unwrap_err();
        assert!(matches!(err, RPCError::Unreachable(_)), "{err:?}");
        assert!(
            err.to_string().contains(&format!("node {TARGET} is not connected")),
            "{err}"
        );
    }

    tracing::info!(node = TARGET, "vote to a registered node whose Raft has stopped");
    {
        let raft = new_target().await?;
        raft.shutdown().await?;
        network.insert(TARGET, raft).await;
        let err = connection.vote(VoteRequest::new(vote(), None), option).await.unwrap_err();
        assert!(matches!(err, RPCError::Unreachable(_)), "{err:?}");
    }
    Ok(())
}

#[tokio::test]
async fn elapsed_deadline_is_timeout_naming_the_rpc() -> anyhow::Result<()> {
    let network = Network::default();
    let mut connection = Connection {
        network: network.clone(),
        target: TARGET,
    };
    let option = RPCOption::new(Duration::from_millis(100));
    let timeout = |action| Timeout {
        action,
        id: SENDER,
        target: TARGET,
        timeout: option.soft_ttl(),
    };
    let snapshot = || Snapshot {
        meta: Default::default(),
        snapshot: io::Cursor::new(vec![]),
    };

    tracing::info!(
        node = TARGET,
        "hold the network's write lock, so that every RPC stalls looking up its target"
    );
    let _stall = network.0.write().await;

    tracing::info!(?option, "each RPC returns a Timeout that names its action and target");
    {
        let err = connection.vote(VoteRequest::new(vote(), None), option.clone()).await.unwrap_err();
        assert_eq!(RPCError::Timeout(timeout(RPCTypes::Vote)), err);

        let err = connection.pre_vote(VoteRequest::new(vote(), None), option.clone()).await.unwrap_err();
        assert_eq!(RPCError::Timeout(timeout(RPCTypes::PreVote)), err);

        let err = connection.append_entries(append(vec![]), option.clone()).await.unwrap_err();
        assert_eq!(RPCError::Timeout(timeout(RPCTypes::AppendEntries)), err);

        let err = connection.full_snapshot(vote(), snapshot(), pending(), option.clone()).await.unwrap_err();
        assert_eq!(StreamingError::Timeout(timeout(RPCTypes::InstallSnapshot)), err);
    }

    tracing::info!("a snapshot whose cancel resolves while it stalls returns Closed");
    {
        let closed = ReplicationClosed::new("test cancel");
        let err = connection.full_snapshot(vote(), snapshot(), ready(closed.clone()), option).await.unwrap_err();
        assert_eq!(StreamingError::Closed(closed), err);
    }
    Ok(())
}

#[tokio::test]
async fn codec_failure_is_network_error_with_its_cause() -> anyhow::Result<()> {
    let network = Network::default();
    let mut connection = Connection {
        network: network.clone(),
        target: TARGET,
    };
    let option = RPCOption::new(Duration::from_secs(10));

    tracing::info!(node = TARGET, "register a running Raft, so that the target is present");
    let raft = {
        let raft = new_target().await?;
        network.insert(TARGET, raft.clone()).await;
        raft
    };

    tracing::info!("append a 9 MiB entry, over the codec's 8 MiB frame limit, which encoding rejects");
    {
        let data = ArchiveBuffer::new("key", &"v".repeat(9 * 1024 * 1024))?;
        let log_id = LogId::new(CommittedLeaderId::new(1, SENDER), 1);
        let request = append(vec![Entry::new(log_id, Payload::Normal(data))]);
        let err = connection.append_entries(request, option).await.unwrap_err();
        assert!(matches!(err, RPCError::Network(_)), "{err:?}");
        assert!(err.to_string().contains("the size limit has been reached"), "{err}");
    }
    raft.shutdown().await?;
    Ok(())
}
