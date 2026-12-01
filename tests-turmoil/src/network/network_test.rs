//! Tests that a [`TurmoilConnection`] call that does not finish its exchange, because it was
//! canceled, dropped, or timed out, leaves no byte of that exchange to the next call.
//!
//! A scripted server answers each snapshot with a vote whose term is the snapshot's last log
//! index, so a reply names the snapshot it acknowledges even though every request carries the
//! same vote.

use std::future::Future;
use std::future::pending;
use std::io;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use openraft::error::ReplicationClosed;
use openraft::error::StreamingError;
use openraft::impls::leader_id_adv::LeaderId;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::vote::RaftLeaderId;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use turmoil::net::TcpListener;
use turmoil::net::TcpStream;

use super::SnapshotRequest;
use super::TurmoilConnection;
use super::TurmoilNetwork;
use super::deser;
use super::ser;
use crate::typ::*;

/// The server holds back its reply to the snapshot at this index for [`HOLD`].
const HELD_REPLY: u64 = 10;

/// The server sends the first half of its reply to the snapshot at this index, then holds back the
/// rest for [`HOLD`].
const HALF_SENT_REPLY: u64 = 20;

/// The server closes the connection after it replies to the snapshot at this index.
const LAST_ON_CONNECTION: u64 = 30;

/// How long the server holds back a reply: longer than the client waits before it gives up on the
/// call, shorter than [`PATIENT`], so a stale reply on a reused stream reaches the next call.
const HOLD: Duration = Duration::from_secs(10);

/// The hard TTL of a call that waits for its reply even when the reply is held back.
const PATIENT: Duration = Duration::from_secs(60);

/// When the client gives up on a call whose reply the server holds back.
const GIVE_UP: Duration = Duration::from_secs(1);

/// The reply that acknowledges the snapshot at `index`.
fn ack(index: u64) -> SnapshotResponse {
    SnapshotResponse::new(Vote::new(index, 1))
}

/// A snapshot whose last log id is at `index`.
fn snapshot(index: u64) -> Snapshot {
    Snapshot {
        meta: SnapshotMeta {
            last_log_id: Some(LogId::new(LeaderId::new(1, 1), index)),
            last_membership: StoredMembership::default(),
        },
        snapshot: Cursor::new(vec![index as u8; 16]),
    }
}

/// Send the snapshot at `index` under the same leader vote as every other call.
async fn send(
    conn: &mut TurmoilConnection,
    index: u64,
    cancel: impl Future<Output = ReplicationClosed> + Send + 'static,
    hard_ttl: Duration,
) -> Result<SnapshotResponse, StreamingError<TypeConfig>> {
    conn.full_snapshot(Vote::new(1, 1), snapshot(index), cancel, RPCOption::new(hard_ttl)).await
}

/// Accept connections, counting them in `accepted`, and serve each one.
async fn listen(accepted: Arc<AtomicU64>) -> turmoil::Result {
    let listener = TcpListener::bind("0.0.0.0:9000").await?;
    loop {
        let (stream, _addr) = listener.accept().await?;
        accepted.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(serve(stream));
    }
}

/// Answer the snapshots sent on one connection in order, in the framing of `handle_rpc`.
async fn serve(mut stream: TcpStream) -> io::Result<()> {
    loop {
        let _rpc_type = stream.read_u8().await?;
        let len = stream.read_u32().await?;
        let mut payload = vec![0u8; len as usize];
        stream.read_exact(&mut payload).await?;

        let req: SnapshotRequest = deser(&payload)?;
        let index = req.meta.last_log_id.map_or(0, |log_id| log_id.index);
        let reply = ser(&ack(index))?;
        let mut frame = (reply.len() as u32).to_be_bytes().to_vec();
        frame.extend(reply);

        match index {
            HELD_REPLY => {
                tokio::time::sleep(HOLD).await;
                stream.write_all(&frame).await?;
            }
            HALF_SENT_REPLY => {
                let (head, tail) = frame.split_at(frame.len() / 2);
                stream.write_all(head).await?;
                tokio::time::sleep(HOLD).await;
                stream.write_all(tail).await?;
            }
            LAST_ON_CONNECTION => {
                stream.write_all(&frame).await?;
                return Ok(());
            }
            _ => stream.write_all(&frame).await?,
        }
    }
}

/// Run `client` with a new connection to the server and the server's count of accepted
/// connections.
fn simulate<F, Fut>(client: F)
where
    F: FnOnce(TurmoilConnection, Arc<AtomicU64>) -> Fut + 'static,
    Fut: Future<Output = turmoil::Result>,
{
    let mut sim = turmoil::Builder::new().simulation_duration(Duration::from_secs(120)).rng_seed(0x5eed).build();

    let accepted = Arc::new(AtomicU64::new(0));
    let counter = accepted.clone();
    sim.host("server", move || listen(counter.clone()));

    sim.client("client", async move {
        let node = Node {
            addr: "server:9000".to_string(),
        };
        let conn = TurmoilNetwork.new_client(1, &node).await;
        client(conn, accepted).await
    });

    sim.run().expect("client failed");
}

#[test]
fn successful_exchanges_reuse_the_connection() {
    simulate(|mut conn, accepted| async move {
        for index in [1, 2] {
            let resp = send(&mut conn, index, pending(), PATIENT).await?;
            assert_eq!(resp, ack(index));
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        Ok(())
    });
}

#[test]
fn canceled_snapshot_with_pending_reply_does_not_ack_the_next_snapshot() {
    simulate(|mut conn, accepted| async move {
        tracing::info!("cancel snapshot {HELD_REPLY} while the server holds back its reply");
        {
            let cancel = async {
                tokio::time::sleep(GIVE_UP).await;
                ReplicationClosed::new("test cancels the transfer")
            };
            let res = send(&mut conn, HELD_REPLY, cancel, PATIENT).await;
            assert!(matches!(res, Err(StreamingError::Closed(_))), "got: {res:?}");
        }

        let next = HELD_REPLY + 1;
        tracing::info!("send snapshot {next} under the same vote before the held reply arrives");
        {
            let resp = send(&mut conn, next, pending(), PATIENT).await?;
            assert_eq!(resp, ack(next));
            assert_eq!(accepted.load(Ordering::SeqCst), 2);
        }
        Ok(())
    });
}

#[test]
fn dropped_call_with_partial_reply_does_not_desync_the_next_call() {
    simulate(|mut conn, accepted| async move {
        tracing::info!("drop the call for snapshot {HALF_SENT_REPLY} after half of its reply arrived");
        {
            let call = send(&mut conn, HALF_SENT_REPLY, pending(), PATIENT);
            let res = tokio::time::timeout(GIVE_UP, call).await;
            assert!(res.is_err(), "the reply must still be incomplete, got: {res:?}");
        }

        let next = HALF_SENT_REPLY + 1;
        tracing::info!("send snapshot {next} before the rest of the partial reply arrives");
        {
            let resp = send(&mut conn, next, pending(), PATIENT).await?;
            assert_eq!(resp, ack(next));
            assert_eq!(accepted.load(Ordering::SeqCst), 2);
        }
        Ok(())
    });
}

#[test]
fn timed_out_call_does_not_ack_the_next_call() {
    simulate(|mut conn, accepted| async move {
        tracing::info!("time out the call for snapshot {HELD_REPLY} while the server holds back its reply");
        {
            let res = send(&mut conn, HELD_REPLY, pending(), GIVE_UP).await;
            assert!(matches!(res, Err(StreamingError::Unreachable(_))), "got: {res:?}");
        }

        let next = HELD_REPLY + 1;
        tracing::info!("send snapshot {next} before the held reply arrives");
        {
            let resp = send(&mut conn, next, pending(), PATIENT).await?;
            assert_eq!(resp, ack(next));
            assert_eq!(accepted.load(Ordering::SeqCst), 2);
        }
        Ok(())
    });
}

#[test]
fn call_on_a_connection_closed_by_the_server_reconnects_once() {
    simulate(|mut conn, accepted| async move {
        tracing::info!("snapshot {LAST_ON_CONNECTION} succeeds, then the server closes the cached connection");
        {
            let resp = send(&mut conn, LAST_ON_CONNECTION, pending(), PATIENT).await?;
            assert_eq!(resp, ack(LAST_ON_CONNECTION));
        }

        let next = LAST_ON_CONNECTION + 1;
        tracing::info!("snapshot {next} fails on the closed connection and succeeds on a new one");
        {
            let resp = send(&mut conn, next, pending(), PATIENT).await?;
            assert_eq!(resp, ack(next));
            assert_eq!(accepted.load(Ordering::SeqCst), 2);
        }
        Ok(())
    });
}
