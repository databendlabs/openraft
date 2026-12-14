use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fs;
use std::future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream;
use http_body_util::BodyExt;
use http_body_util::StreamBody;
use hyper::Request;
use hyper::Response;
use hyper::body::Frame;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use openraft::Membership;
use openraft::NodeInfo;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::ReplicationClosed;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;
use raft_kv_rocksdb::TypeConfig;
use raft_kv_rocksdb::network::NetworkFactory;
use raft_kv_rocksdb::typ::Fatal;
use raft_kv_rocksdb::typ::RaftError;
use raft_kv_rocksdb::typ::Snapshot;
use raft_kv_rocksdb::typ::SnapshotData;
use raft_kv_rocksdb::typ::SnapshotMeta;
use raft_kv_rocksdb::typ::SnapshotResponse;
use raft_kv_rocksdb::typ::StorageError;
use raft_kv_rocksdb::typ::StoredMembership;
use raft_kv_rocksdb::typ::StreamingError;
use raft_kv_rocksdb::typ::Vote;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::node::Node;
use crate::node::TIMEOUT;

/// Size of the file the sender reads while the server removes the next one.
///
/// The HTTP client and the loopback socket hold far less than this before the server reads, so
/// the sender is still reading this file when the server removes the next one.
const LARGE_FILE_SIZE: usize = 16 * 1024 * 1024;

/// A leader stops with the storage error when it cannot read the checkpoint it replicates.
#[test]
fn test_unreadable_checkpoint_stops_the_leader() -> anyhow::Result<()> {
    const PORT_BASE: u16 = 25000;
    TypeConfig::run(async {
        let leader = Node::new(1, PORT_BASE).await?;
        let learner = Node::new(2, PORT_BASE).await?;
        leader.initialize().await?;

        tracing::info!(
            addr = learner.raft_addr(),
            "Send a readable checkpoint straight through the sender"
        );
        {
            leader.write("key", "installed").await?;
            let snapshot = leader.build_snapshot().await?;
            let vote = leader.raft().metrics().borrow_watched().vote;
            let node = NodeInfo::new(learner.raft_addr(), learner.api_addr());
            let mut network = NetworkFactory::new().new_client(2, &node).await;
            let cancel = future::pending();
            let response = network.full_snapshot(vote, snapshot, cancel, RPCOption::new(TIMEOUT)).await?;
            assert_eq!(SnapshotResponse::new(vote), response);
            let expected_data = leader.data().await?;
            let actual_data = learner.data().await?;
            assert_eq!(expected_data, actual_data);
            let expected_state = leader.applied_state().await?;
            let actual_state = learner.applied_state().await?;
            assert_eq!(expected_state, actual_state);
        }

        tracing::info!("Remove a newer checkpoint whose logs are purged, the learner's only way to catch up");
        let expected = {
            leader.write("key", "unreadable").await?;
            let snapshot = leader.build_snapshot().await?;
            leader.purge(&snapshot).await?;
            let path = snapshot.snapshot.db_path();
            fs::remove_dir_all(path)?;
            let error = fs::read_dir(path).err().context("a removed directory cannot be listed")?;
            let source = TypeConfig::err_from_error(&error);
            StorageError::read_snapshot(Some(snapshot.meta.signature()), source)
        };

        tracing::info!("Replicate to the learner, which stops the leader instead of retrying");
        {
            let node = NodeInfo::new(learner.raft_addr(), learner.api_addr());
            // The failed transfer may stop the leader before it answers, so only the running state
            // below is checked.
            leader.raft().add_learner(2, node, false).await.ok();
            let wait = leader.raft().wait(Some(TIMEOUT));
            let metrics = wait.metrics(|m| m.running_state.is_err(), "leader stops").await?;
            assert_eq!(Err(Fatal::StorageError(expected)), metrics.running_state);
        }

        leader.cleanup().await?;
        learner.cleanup().await?;
        Ok(())
    })
}

/// The sender reports a failed read of the local checkpoint as a storage error, and a refused
/// connection as a transport error.
#[test]
fn test_sender_tells_local_reads_from_transport() -> anyhow::Result<()> {
    TypeConfig::run(async {
        crate::util::init_observability();
        let base_dir = tempfile::tempdir()?;
        let meta = SnapshotMeta {
            last_log_id: Some(log_id::<TypeConfig>(1, 1, 5)),
            last_membership: StoredMembership::default(),
            last_timestamp: Default::default(),
        };
        let vote = Vote::new_committed(1, 1);
        let read_error = |error: &std::io::Error| {
            let source = TypeConfig::err_from_error(error);
            let error = StorageError::read_snapshot(Some(meta.signature()), source);
            Err(StreamingError::StorageError(error))
        };

        tracing::info!(dir = %base_dir.path().display(), "Fail the scan of a checkpoint directory that is gone");
        {
            let checkpoint = SnapshotData::new_empty(base_dir.path())?;
            fs::remove_dir(checkpoint.db_path())?;
            let error = fs::read_dir(checkpoint.db_path()).err().context("a removed directory cannot be listed")?;
            // The scan fails before the sender connects, so nothing listens on this address.
            let node = NodeInfo::new("127.0.0.1:1", "127.0.0.1:1");
            let mut network = NetworkFactory::new().new_client(2, &node).await;
            let snapshot = Snapshot {
                meta: meta.clone(),
                snapshot: checkpoint,
            };
            let cancel = future::pending();
            let result = network.full_snapshot(vote, snapshot, cancel, RPCOption::new(TIMEOUT)).await;
            assert_eq!(read_error(&error), result);
        }

        tracing::info!(
            LARGE_FILE_SIZE,
            "Fail to open a file that is removed while the body is sent"
        );
        {
            let checkpoint = SnapshotData::new_empty(base_dir.path())?;
            fs::write(checkpoint.db_path().join("a"), vec![0; LARGE_FILE_SIZE])?;
            let removed = checkpoint.db_path().join("b");
            fs::write(&removed, b"b")?;
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?.to_string();
            let node = NodeInfo::new(&addr, &addr);
            let mut network = NetworkFactory::new().new_client(2, &node).await;
            let snapshot = Snapshot {
                meta: meta.clone(),
                snapshot: checkpoint,
            };
            let cancel = future::pending();
            let send = network.full_snapshot(vote, snapshot, cancel, RPCOption::new(TIMEOUT));
            let serve = async {
                let (mut connection, _) = tokio::time::timeout(TIMEOUT, listener.accept()).await??;
                fs::remove_file(&removed)?;
                let error = fs::File::open(&removed).err().context("a removed file cannot be opened")?;
                // Read the request until the sender closes or resets the connection.
                tokio::io::copy(&mut connection, &mut tokio::io::sink()).await.ok();
                Ok::<_, anyhow::Error>(error)
            };
            let (result, error) = tokio::join!(send, serve);
            assert_eq!(read_error(&error?), result);
        }

        tracing::info!("Keep a refused connection a transport failure");
        {
            let checkpoint = SnapshotData::new_empty(base_dir.path())?;
            fs::write(checkpoint.db_path().join("a"), b"a")?;
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?.to_string();
            drop(listener);
            let node = NodeInfo::new(&addr, &addr);
            let mut network = NetworkFactory::new().new_client(2, &node).await;
            let snapshot = Snapshot {
                meta: meta.clone(),
                snapshot: checkpoint,
            };
            let cancel = future::pending();
            let result = network.full_snapshot(vote, snapshot, cancel, RPCOption::new(TIMEOUT)).await;
            let unreachable = matches!(result, Err(StreamingError::Unreachable(_)));
            assert!(unreachable, "{result:?}");
        }

        Ok(())
    })
}

/// Cancelling a transfer stops the sender while it waits for the body of a reply whose headers
/// have arrived.
#[test]
fn test_cancel_while_the_reply_body_is_pending() -> anyhow::Result<()> {
    TypeConfig::run(async {
        crate::util::init_observability();
        let base_dir = tempfile::tempdir()?;
        let meta = SnapshotMeta {
            last_log_id: Some(log_id::<TypeConfig>(1, 1, 5)),
            last_membership: StoredMembership::default(),
            last_timestamp: Default::default(),
        };
        let vote = Vote::new_committed(1, 1);

        tracing::info!("Serve a receiver that reads the whole checkpoint, then sends the headers and half the reply");
        let (addr, received) = {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?.to_string();
            let reply = serde_json::to_vec(&Ok::<_, RaftError>(SnapshotResponse::new(vote)))?;
            let half = Bytes::copy_from_slice(&reply[..reply.len() / 2]);
            let received = Arc::new(Notify::new());
            let notify = received.clone();
            tokio::spawn(async move {
                let (connection, _) = listener.accept().await?;
                let service = service_fn(move |request: Request<Incoming>| {
                    let half = half.clone();
                    let notify = notify.clone();
                    async move {
                        request.into_body().collect().await?;
                        notify.notify_one();
                        let first = stream::once(future::ready(Ok::<_, Infallible>(Frame::data(half))));
                        let body = StreamBody::new(first.chain(stream::pending()));
                        Ok::<_, hyper::Error>(Response::new(body))
                    }
                });
                http1::Builder::new().serve_connection(TokioIo::new(connection), service).await?;
                Ok::<_, anyhow::Error>(())
            });
            (addr, received)
        };

        let delay = Duration::from_millis(100);
        tracing::info!(
            addr,
            ?delay,
            "Cancel after the receiver reads the checkpoint, once the sender waits for the reply body"
        );
        {
            let checkpoint = SnapshotData::new_empty(base_dir.path())?;
            fs::write(checkpoint.db_path().join("a"), b"a")?;
            let node = NodeInfo::new(&addr, &addr);
            let mut network = NetworkFactory::new().new_client(2, &node).await;
            let snapshot = Snapshot {
                meta,
                snapshot: checkpoint,
            };
            let closed = ReplicationClosed::new("cancelled while the reply body is pending");
            let cancel = {
                let closed = closed.clone();
                async move {
                    received.notified().await;
                    tokio::time::sleep(delay).await;
                    closed
                }
            };
            let result = network.full_snapshot(vote, snapshot, cancel, RPCOption::new(TIMEOUT)).await;
            assert_eq!(Err(StreamingError::Closed(closed)), result);
        }

        Ok(())
    })
}

/// The sender refuses metadata that the receiver would reject before it connects, and reports it
/// as unreachable, so that the replication backs off instead of sending it again at once.
#[test]
fn test_sender_refuses_metadata_too_large_for_the_receiver() -> anyhow::Result<()> {
    TypeConfig::run(async {
        crate::util::init_observability();
        let base_dir = tempfile::tempdir()?;
        let addr_size = 2 * dir_transfer::MAX_CHUNK_SIZE;

        tracing::info!(
            addr_size,
            "Send a checkpoint whose node address is longer than a message"
        );
        {
            let addr = "x".repeat(addr_size);
            let nodes = BTreeMap::from([(1, NodeInfo::new(&addr, ""))]);
            let members = Membership::new(vec![BTreeSet::from([1])], nodes)?;
            let snapshot = Snapshot {
                meta: SnapshotMeta {
                    last_log_id: Some(log_id::<TypeConfig>(1, 1, 5)),
                    last_membership: StoredMembership::new(Some(log_id::<TypeConfig>(1, 1, 1)), members),
                    last_timestamp: Default::default(),
                },
                snapshot: SnapshotData::new_empty(base_dir.path())?,
            };
            // A refused connection is also unreachable, so the reason tells the two apart.
            let node = NodeInfo::new("127.0.0.1:1", "127.0.0.1:1");
            let mut network = NetworkFactory::new().new_client(2, &node).await;
            let vote = Vote::new_committed(1, 1);
            let cancel = future::pending();
            let result = network.full_snapshot(vote, snapshot, cancel, RPCOption::new(TIMEOUT)).await;
            let Err(StreamingError::Unreachable(error)) = result else {
                anyhow::bail!("expected Unreachable, got {result:?}");
            };
            let reason = error.to_string();
            let refused =
                reason.contains("snapshot vote and meta of") && reason.contains("exceeds the receiver's limit");
            assert!(refused, "{reason}");
        }

        Ok(())
    })
}
