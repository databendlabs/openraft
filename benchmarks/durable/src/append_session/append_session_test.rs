use std::io;

use openraft::NodeInfo;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::testing::blank_ent;
use raft_kv_log_wal_sm_mem::TypeConfig;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio_util::codec::Framed;

use super::*;
use crate::rpc_client::NetworkFactory;

/// Accept one connection on `listener` as a follower does, and upgrade it to the frames of
/// [`append_stream`].
async fn accept_upgraded(listener: &TcpListener) -> io::Result<Framed<TcpStream, LengthDelimitedCodec>> {
    let (mut socket, _) = listener.accept().await?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8; 1];
        socket.read_exact(&mut byte).await?;
        head.push(byte[0]);
    }
    let switched = format!(
        "HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: {}\r\n\r\n",
        append_stream::PROTOCOL
    );
    socket.write_all(switched.as_bytes()).await?;
    Ok(Framed::new(socket, append_stream::codec()))
}

/// The frame of a follower's answer.
fn reply(answer: AppendReply<TypeConfig>) -> io::Result<Bytes> {
    let answer: Result<AppendReply<TypeConfig>, RaftError<TypeConfig>> = Ok(answer);
    Ok(Bytes::from(serde_json::to_vec(&answer)?))
}

/// A request from leader 2 at term 1 carrying entry `index`.
///
/// The write trace is one per process, so each test that runs with it sends indexes of its own:
/// `rpc_server`'s trace test looks for index 0.
fn request(index: u64) -> AppendEntriesRequest<TypeConfig> {
    AppendEntriesRequest {
        vote: openraft::impls::Vote::new_committed(1, 2),
        prev_log_id: None,
        entries: vec![blank_ent::<TypeConfig>(1, 2, index)],
        leader_commit: None,
    }
}

/// A follower that closes the connection after it upgraded it, before it answered, must end
/// the stream with an error: Openraft would take a stream that just ends as finished.
#[tokio::test]
async fn a_follower_that_closes_the_stream_first_fails_it() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let node = NodeInfo {
        raft_addr: listener.local_addr()?.to_string(),
        data: String::new(),
    };

    tracing::info!("a follower upgrades the first connection, then closes it");
    let follower = tokio::spawn(async move {
        let frames = accept_upgraded(&listener).await?;
        drop(frames);
        io::Result::Ok(())
    });

    tracing::info!("the leader sends entry 10 and keeps its requests open: the stream fails");
    {
        let input = futures::stream::iter([request(10)]).chain(futures::stream::pending());
        let mut client = RaftNetworkFactory::<TypeConfig>::new_client(&mut NetworkFactory::new()?, 1, &node).await;
        let option = RPCOption::new(Duration::from_secs(5));
        let mut replies = client.stream_append(input, option).await.map_err(io::Error::other)?;

        let first = tokio::time::timeout(Duration::from_secs(5), replies.next()).await?;
        let unreachable = matches!(first, Some(Err(RPCError::Unreachable(_))));
        assert!(unreachable, "expect an Unreachable error, got {first:?}");
        let after = replies.next().await;
        assert!(after.is_none(), "the stream ends after its error");
    }

    follower.await.map_err(io::Error::other)??;
    Ok(())
}

/// A session capped at one request in flight sends the next only after the follower has
/// answered the one before.
#[tokio::test]
async fn a_capped_session_sends_no_request_past_its_cap() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let node = NodeInfo {
        raft_addr: listener.local_addr()?.to_string(),
        data: String::new(),
    };

    tracing::info!("a follower upgrades the connection, then answers one request at a time");
    let follower = tokio::spawn(async move {
        let mut frames = accept_upgraded(&listener).await?;
        let accepted = reply(AppendReply::Accepted(None))?;

        let first = frames.next().await.transpose()?;
        assert!(first.is_some(), "the first request arrives");
        let early = tokio::time::timeout(Duration::from_millis(200), frames.next()).await;
        assert!(early.is_err(), "no second request before the first is answered");

        frames.send(accepted.clone()).await?;
        let second = tokio::time::timeout(Duration::from_secs(5), frames.next()).await?.transpose()?;
        assert!(second.is_some(), "the second request follows the first answer");
        frames.send(accepted).await?;
        io::Result::Ok(())
    });

    tracing::info!("the leader, capped at 1, has entries 20 and 21 to send");
    {
        let input = futures::stream::iter([request(20), request(21)]).chain(futures::stream::pending());
        let mut factory = NetworkFactory::new()?.with_max_in_flight(1);
        let mut client = RaftNetworkFactory::<TypeConfig>::new_client(&mut factory, 1, &node).await;
        let option = RPCOption::new(Duration::from_secs(5));
        let mut replies = client.stream_append(input, option).await.map_err(io::Error::other)?;

        for nth in 1..=2 {
            let reply = tokio::time::timeout(Duration::from_secs(5), replies.next()).await?;
            assert!(matches!(reply, Some(Ok(Ok(None)))), "reply {nth}: {reply:?}");
        }
    }

    follower.await.map_err(io::Error::other)??;
    Ok(())
}

/// Send `requests` as one session of `client`, which ends with them, and return its replies.
async fn session(
    client: &mut crate::rpc_client::Client<TypeConfig>,
    requests: Vec<AppendEntriesRequest<TypeConfig>>,
) -> io::Result<Vec<Reply<TypeConfig>>> {
    let option = RPCOption::new(Duration::from_secs(5));
    let replies = client.stream_append(futures::stream::iter(requests), option).await.map_err(io::Error::other)?;
    tokio::time::timeout(Duration::from_secs(5), replies.collect()).await.map_err(io::Error::other)
}

/// A session that ends with every request accepted leaves its connection to the client's next
/// session, as a heartbeat does: the follower sees one connection for both.
#[tokio::test]
async fn a_clean_session_leaves_its_connection_to_the_next() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let node = NodeInfo {
        raft_addr: listener.local_addr()?.to_string(),
        data: String::new(),
    };

    tracing::info!("a follower answers every request on its first connection and accepts no other");
    let follower = tokio::spawn(async move {
        let mut frames = accept_upgraded(&listener).await?;
        for _ in 0..2 {
            assert!(frames.next().await.transpose()?.is_some(), "a request arrives");
            frames.send(reply(AppendReply::Accepted(None))?).await?;
        }
        let second = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(second.is_err(), "no second connection");
        io::Result::Ok(())
    });

    tracing::info!("the leader sends entry 100, then entry 101, each as a session of its own");
    {
        let mut client = RaftNetworkFactory::<TypeConfig>::new_client(&mut NetworkFactory::new()?, 1, &node).await;
        for index in 100..102 {
            let replies = session(&mut client, vec![request(index)]).await?;
            assert!(matches!(replies[..], [Ok(Ok(None))]), "session {index}: {replies:?}");
        }
        follower.await.map_err(io::Error::other)??;
    }
    Ok(())
}

/// A session whose request the follower rejects leaves no connection: the follower's
/// `Raft::stream_append()` has ended, so the next session opens a new one.
#[tokio::test]
async fn a_rejected_session_leaves_no_connection() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let node = NodeInfo {
        raft_addr: listener.local_addr()?.to_string(),
        data: String::new(),
    };

    tracing::info!("a follower rejects the first request, keeps that connection open, and answers on a second one");
    let follower = tokio::spawn(async move {
        let mut first = accept_upgraded(&listener).await?;
        assert!(first.next().await.transpose()?.is_some(), "the first request arrives");
        first
            .send(reply(AppendReply::HigherVote(openraft::impls::Vote::new_committed(
                2, 3,
            )))?)
            .await?;

        let mut second = tokio::time::timeout(Duration::from_secs(5), accept_upgraded(&listener)).await??;
        assert!(
            second.next().await.transpose()?.is_some(),
            "the second request arrives on a new connection"
        );
        second.send(reply(AppendReply::Accepted(None))?).await?;
        drop(first);
        io::Result::Ok(())
    });

    tracing::info!("the leader's first session is rejected; its second must use a new connection");
    {
        let mut client = RaftNetworkFactory::<TypeConfig>::new_client(&mut NetworkFactory::new()?, 1, &node).await;
        let rejected = session(&mut client, vec![request(200)]).await?;
        assert!(matches!(rejected[..], [Ok(Err(_))]), "{rejected:?}");
        let accepted = session(&mut client, vec![request(201)]).await?;
        assert!(matches!(accepted[..], [Ok(Ok(None))]), "{accepted:?}");
        follower.await.map_err(io::Error::other)??;
    }
    Ok(())
}

/// A connection that the follower closed between two sessions is not reused: the next session
/// opens a new one instead of failing, as after a follower restarts.
#[tokio::test]
async fn a_connection_the_follower_closed_is_replaced() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let node = NodeInfo {
        raft_addr: listener.local_addr()?.to_string(),
        data: String::new(),
    };
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();

    tracing::info!("a follower answers one request, closes the connection, then answers on a new one");
    let follower = tokio::spawn(async move {
        let mut first = accept_upgraded(&listener).await?;
        assert!(first.next().await.transpose()?.is_some(), "the first request arrives");
        first.send(reply(AppendReply::Accepted(None))?).await?;
        drop(first);
        closed_tx.send(()).ok();

        let mut second = tokio::time::timeout(Duration::from_secs(5), accept_upgraded(&listener)).await??;
        assert!(
            second.next().await.transpose()?.is_some(),
            "the second request arrives on a new connection"
        );
        second.send(reply(AppendReply::Accepted(None))?).await?;
        io::Result::Ok(())
    });

    tracing::info!("the leader's second session starts after the follower closed the first connection");
    {
        let mut client = RaftNetworkFactory::<TypeConfig>::new_client(&mut NetworkFactory::new()?, 1, &node).await;
        let first = session(&mut client, vec![request(300)]).await?;
        assert!(matches!(first[..], [Ok(Ok(None))]), "{first:?}");

        closed_rx.await.map_err(io::Error::other)?;
        // The end of the connection reaches this side once the runtime polls the socket again.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let second = session(&mut client, vec![request(301)]).await?;
        assert!(matches!(second[..], [Ok(Ok(None))]), "{second:?}");
        follower.await.map_err(io::Error::other)??;
    }
    Ok(())
}
