//! The leader's side of a streamed AppendEntries session, see [`crate::append_stream`].

use std::collections::VecDeque;

use bytes::Bytes;
use futures::SinkExt;
use futures::Stream;
use futures::StreamExt;
use openraft::RaftTypeConfig;
use openraft::errors::NetworkError;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::Timeout;
use openraft::errors::Unreachable;
use openraft::network::RPCTypes;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftVote;
use reqwest::Client as HttpClient;
use reqwest::StatusCode;
use reqwest::Upgraded;
use reqwest::header::CONNECTION;
use reqwest::header::UPGRADE;
use tokio::io::ReadHalf;
use tokio::io::WriteHalf;
use tokio::time::Duration;
use tokio::time::Instant;
use tokio_util::codec::FramedRead;
use tokio_util::codec::FramedWrite;
use tokio_util::codec::LengthDelimitedCodec;

use crate::append_reply::AppendReply;
use crate::append_stream;
use crate::rpc_client::rpc_error;
use crate::write_trace;

/// A request sent and not answered yet.
struct Sent<C>
where C: RaftTypeConfig
{
    /// The leader that sent it, which a [`Timeout`] error names.
    from: C::NodeId,
    /// The first and last index of its entries, whose reply decoding the write trace records.
    entries: Option<(u64, u64)>,
    at: Instant,
}

/// One session: the leader's requests, `input`, and the connection that carries them.
///
/// The connection opens when `input` yields its first request, as the default
/// `stream_append_sequential()` sends its first request then. The task that polls the response
/// stream also polls `input` and writes the requests, so the log reads and the JSON coding of a
/// session run on the replication task, as the write trace expects.
pub(crate) struct AppendSession<C, S>
where C: RaftTypeConfig
{
    input: S,
    input_ended: bool,
    client: HttpClient,
    url: String,
    target: C::NodeId,
    /// `target` as the write trace names the peer of a step.
    peer: String,
    /// How long the connection may take to open, and a sent request to be answered.
    timeout: Duration,
    /// How many requests the session sends before their answers; it reads `input` no further while
    /// that many are unanswered, so the entries appended meanwhile go in the next request.
    max_in_flight: usize,
    connection: Option<Connection>,
    sent: VecDeque<Sent<C>>,
    /// Set once the response stream has yielded an error, after which it ends.
    failed: bool,
}

struct Connection {
    replies: FramedRead<ReadHalf<Upgraded>, LengthDelimitedCodec>,
    requests: FramedWrite<WriteHalf<Upgraded>, LengthDelimitedCodec>,
}

type Reply<C> = Result<AppendResult<C>, RPCError<C>>;

impl<C, S> AppendSession<C, S>
where
    C: RaftTypeConfig,
    S: Stream<Item = AppendEntriesRequest<C>> + Unpin,
{
    pub(crate) fn new(
        input: S,
        client: HttpClient,
        addr: &str,
        target: C::NodeId,
        peer: String,
        timeout: Duration,
        max_in_flight: usize,
    ) -> Self {
        Self {
            input,
            input_ended: false,
            client,
            url: format!("http://{addr}{}", append_stream::PATH),
            target,
            peer,
            timeout,
            max_in_flight,
            connection: None,
            sent: VecDeque::new(),
            failed: false,
        }
    }

    /// The replies, one per request, in order. The stream ends once `input` has ended and every
    /// request is answered, and ends with an error when the follower closes the connection first.
    pub(crate) fn into_stream(self) -> impl Stream<Item = Reply<C>> {
        futures::stream::unfold(self, |mut session| async move {
            let reply = session.next_reply().await?;
            session.failed = reply.is_err();
            Some((reply, session))
        })
    }

    async fn next_reply(&mut self) -> Option<Reply<C>> {
        if self.failed {
            return None;
        }
        if self.connection.is_none() {
            let request = self.input.next().await?;
            let from = request.vote.leader_id().node_id().clone();
            if let Err(error) = self.open(from).await {
                return Some(Err(error));
            }
            if let Err(error) = self.send(request).await {
                return Some(Err(error));
            }
        }

        loop {
            if self.input_ended && self.sent.is_empty() {
                return None;
            }
            let room = !self.input_ended && self.sent.len() < self.max_in_flight;
            let deadline = self.sent.front().map(|sent| sent.at + self.timeout);

            let event = {
                let connection = self.connection.as_mut().expect("opened above");
                tokio::select! {
                    biased;
                    frame = connection.replies.next() => Event::Frame(frame),
                    request = self.input.next(), if room => Event::Request(request),
                    _ = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                        Event::Late
                    }
                }
            };

            match event {
                Event::Frame(frame) => return Some(self.decode(frame)),
                Event::Request(Some(request)) => {
                    if let Err(error) = self.send(request).await {
                        return Some(Err(error));
                    }
                }
                Event::Request(None) => {
                    self.input_ended = true;
                    // The follower answers what it has read, then closes the connection.
                    let connection = self.connection.as_mut().expect("opened above");
                    SinkExt::<Bytes>::close(&mut connection.requests).await.ok();
                }
                Event::Late => return Some(Err(self.timed_out())),
            }
        }
    }

    /// Ask the follower to upgrade a connection to [`append_stream::PROTOCOL`]; `from` is the
    /// leader of the first request.
    async fn open(&mut self, from: C::NodeId) -> Result<(), RPCError<C>> {
        let request =
            self.client.post(&self.url).header(CONNECTION, "upgrade").header(UPGRADE, append_stream::PROTOCOL);
        let opening = async {
            let response = request.send().await?;
            if response.status() != StatusCode::SWITCHING_PROTOCOLS {
                return Ok(Err(response.status()));
            }
            response.upgrade().await.map(Ok)
        };
        let opened = tokio::time::timeout(self.timeout, opening).await;
        let upgraded = match opened {
            Err(_elapsed) => {
                return Err(RPCError::Timeout(Timeout {
                    action: RPCTypes::AppendEntries,
                    id: from,
                    target: self.target.clone(),
                    timeout: self.timeout,
                }));
            }
            Ok(Err(error)) => {
                return Err(rpc_error(
                    RPCTypes::AppendEntries,
                    from,
                    &self.target,
                    self.timeout,
                    error,
                ));
            }
            Ok(Ok(Err(status))) => {
                let message = format!("HTTP {status} from {}", self.url);
                return Err(RPCError::Network(NetworkError::from_string(message)));
            }
            Ok(Ok(Ok(upgraded))) => upgraded,
        };
        let (read, write) = tokio::io::split(upgraded);
        self.connection = Some(Connection {
            replies: FramedRead::new(read, append_stream::codec()),
            requests: FramedWrite::new(write, append_stream::codec()),
        });
        Ok(())
    }

    async fn send(&mut self, request: AppendEntriesRequest<C>) -> Result<(), RPCError<C>> {
        let from = request.vote.leader_id().node_id().clone();
        let entries = write_trace::indexes(&request.entries);

        let encoding = entries.and(write_trace::now());
        let body = serde_json::to_vec(&request).map_err(|e| RPCError::Network(NetworkError::new(&e)))?;
        if let Some((first, last)) = entries {
            write_trace::span("request_encode", first, last, Some(&self.peer), encoding);
        }

        self.sent.push_back(Sent {
            from,
            entries,
            at: Instant::now(),
        });
        let connection = self.connection.as_mut().expect("opened before a send");
        let written = connection.requests.send(Bytes::from(body)).await;
        written.map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))
    }

    /// Decode a reply frame, which answers the oldest request sent.
    fn decode(&mut self, frame: Option<std::io::Result<bytes::BytesMut>>) -> Reply<C> {
        let frame = match frame {
            Some(Ok(frame)) => frame,
            Some(Err(error)) => return Err(RPCError::Unreachable(Unreachable::new(&error))),
            None => {
                let closed = std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "the follower closed the stream before answering every request",
                );
                return Err(RPCError::Unreachable(Unreachable::new(&closed)));
            }
        };
        let Some(sent) = self.sent.pop_front() else {
            let unasked = std::io::Error::other("the follower answered a request that was not sent");
            return Err(RPCError::Network(NetworkError::new(&unasked)));
        };

        let decoding = sent.entries.and(write_trace::now());
        let decoded: Result<Result<AppendReply<C>, RaftError<C>>, _> = serde_json::from_slice(&frame);
        if let Some((first, last)) = sent.entries {
            write_trace::span("response_decode", first, last, Some(&self.peer), decoding);
        }
        let reply = decoded.map_err(|e| RPCError::Network(NetworkError::new(&e)))?;
        let reply = reply.map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))?;
        Ok(reply.into())
    }

    /// The oldest request sent was not answered within the timeout.
    fn timed_out(&self) -> RPCError<C> {
        let oldest = self.sent.front().expect("a deadline needs a request sent");
        RPCError::Timeout(Timeout {
            action: RPCTypes::AppendEntries,
            id: oldest.from.clone(),
            target: self.target.clone(),
            timeout: self.timeout,
        })
    }
}

/// What a session waits for while its connection is open.
enum Event<C>
where C: RaftTypeConfig
{
    /// A reply frame, an error reading it, or the end of the connection.
    Frame(Option<std::io::Result<bytes::BytesMut>>),
    /// The next request, or the end of the requests.
    Request(Option<AppendEntriesRequest<C>>),
    /// The oldest request sent was not answered in time.
    Late,
}

#[cfg(test)]
mod tests {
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

    use super::*;
    use crate::rpc_client::NetworkFactory;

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
            io::Result::Ok(())
        });

        tracing::info!("the leader sends entry 0 and keeps its requests open: the stream fails");
        {
            let request = AppendEntriesRequest {
                vote: openraft::impls::Vote::new_committed(1, 2),
                prev_log_id: None,
                entries: vec![blank_ent::<TypeConfig>(1, 2, 0)],
                leader_commit: None,
            };
            let input = futures::stream::iter([request]).chain(futures::stream::pending());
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
            let mut frames = tokio_util::codec::Framed::new(socket, append_stream::codec());
            let accepted: Result<AppendReply<TypeConfig>, RaftError<TypeConfig>> = Ok(AppendReply::Accepted(None));
            let accepted = Bytes::from(serde_json::to_vec(&accepted)?);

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

        tracing::info!("the leader, capped at 1, has entries 0 and 1 to send");
        {
            let requests = [0, 1].map(|index| AppendEntriesRequest {
                vote: openraft::impls::Vote::new_committed(1, 2),
                prev_log_id: None,
                entries: vec![blank_ent::<TypeConfig>(1, 2, index)],
                leader_commit: None,
            });
            let input = futures::stream::iter(requests).chain(futures::stream::pending());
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
}
