use std::future::Future;
use std::io;
use std::io::Cursor;
use std::io::SeekFrom;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::task::Context;
use std::task::Poll;
use std::time::Duration;

use openraft::Config;
use openraft::OptionalSend;
use openraft::errors::Fatal;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::RemoteError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::network::RPCOption;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::SnapshotResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::SnapshotMetaOf;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::StoredMembershipOf;
use openraft::type_config::alias::VoteOf;
use tokio::io::AsyncRead;
use tokio::io::AsyncSeek;
use tokio::io::ReadBuf;

use super::DEFAULT_SNAPSHOT_CHUNK_SIZE;
use super::Sender;
use crate::network_v1::AppendEntriesResponse;
use crate::network_v1::InstallSnapshotError;
use crate::network_v1::InstallSnapshotRequest;
use crate::network_v1::InstallSnapshotResponse;
use crate::network_v1::RaftNetwork;
use crate::network_v1::SnapshotMeta;
use crate::testing::TestConfig as C;

/// Records every snapshot chunk and answers it with the leader's vote, or, once it has acknowledged
/// `stop_after` chunks, with the fatal error of a stopped node.
struct ChunkRecorder {
    vote: VoteOf<C>,
    requests: Arc<Mutex<Vec<InstallSnapshotRequest<C>>>>,
    stop_after: Option<usize>,
}

impl RaftNetwork<C> for ChunkRecorder {
    async fn append_entries(
        &mut self,
        _rpc: AppendEntriesRequest<C>,
        _option: RPCOption,
    ) -> Result<AppendEntriesResponse<C>, RPCError<C, RaftError<C>>> {
        unreachable!("only snapshot chunks are sent")
    }

    async fn install_snapshot(
        &mut self,
        rpc: InstallSnapshotRequest<C>,
        _option: RPCOption,
    ) -> Result<InstallSnapshotResponse<C>, RPCError<C, RaftError<C, InstallSnapshotError>>> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(rpc);
        if self.stop_after.is_some_and(|acks| requests.len() > acks) {
            let fatal = RaftError::Fatal(Fatal::Stopped);
            return Err(RPCError::RemoteError(RemoteError::new(2, fatal)));
        }
        Ok(InstallSnapshotResponse { vote: self.vote })
    }

    async fn vote(
        &mut self,
        _rpc: VoteRequest<C>,
        _option: RPCOption,
    ) -> Result<VoteResponse<C>, RPCError<C, RaftError<C>>> {
        unreachable!("only snapshot chunks are sent")
    }
}

/// A snapshot source whose end position is `end`, which may differ from the length of `data`,
/// and whose seeks or reads never complete if `stall` names them.
struct TestSource {
    data: Cursor<Vec<u8>>,
    end: u64,
    stall: Option<Stall>,
}

/// The local I/O of a [`TestSource`] that never completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stall {
    Seek,
    Read,
}

impl TestSource {
    fn new(data_len: usize, end: u64, stall: Option<Stall>) -> Self {
        let data = (0..data_len).map(|i| i as u8).collect();
        Self {
            data: Cursor::new(data),
            end,
            stall,
        }
    }
}

impl AsyncRead for TestSource {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.stall == Some(Stall::Read) {
            return Poll::Pending;
        }
        Pin::new(&mut self.data).poll_read(cx, buf)
    }
}

impl AsyncSeek for TestSource {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let position = match position {
            SeekFrom::End(delta) => SeekFrom::Start(self.end.checked_add_signed(delta).unwrap()),
            position => position,
        };
        Pin::new(&mut self.data).start_seek(position)
    }

    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        if self.stall == Some(Stall::Seek) {
            return Poll::Pending;
        }
        Pin::new(&mut self.data).poll_complete(cx)
    }
}

/// The offset, length, and `done` flag of a sent chunk.
type Chunk = (u64, usize, bool);

/// Sends `source` to a [`ChunkRecorder`] that stops after `stop_after` chunks, without a chunk
/// size hint, and returns the result with every chunk sent.
///
/// A transfer that does not end within 10 seconds fails the test, instead of hanging it.
async fn send<F>(
    source: TestSource,
    cancel: F,
    stop_after: Option<usize>,
) -> (Result<SnapshotResponse<C>, StreamingError<C>>, Vec<Chunk>)
where
    F: Future<Output = ReplicationClosed> + OptionalSend + 'static,
{
    let vote = VoteOf::<C>::new_committed(1, 1);
    let snapshot = SnapshotOf::<C, TestSource> {
        meta: SnapshotMetaOf::<C> {
            last_log_id: Some(log_id::<C>(1, 1, 5)),
            last_membership: StoredMembershipOf::<C>::default(),
            last_timestamp: Default::default(),
        },
        snapshot: source,
    };

    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut recorder = ChunkRecorder {
        vote,
        requests: requests.clone(),
        stop_after,
    };
    let option = RPCOption::new(Duration::from_secs(5));

    let sending = Sender::<C, TestSource>::send_snapshot(&mut recorder, vote, snapshot, cancel, option);
    let result = C::timeout(Duration::from_secs(10), sending).await.expect("the transfer ends");

    let sent = requests.lock().unwrap().iter().map(|req| (req.offset, req.data.len(), req.done)).collect();
    (result, sent)
}

/// An option built by `RPCOption::new()` has no chunk size hint: the adapter sends the snapshot
/// in chunks of the default `Config::snapshot_max_chunk_size`.
#[test]
fn full_snapshot_without_chunk_size_hint_uses_default_chunk_size() {
    let default_chunk_size = Config::default().snapshot_max_chunk_size;
    assert_eq!(default_chunk_size, DEFAULT_SNAPSHOT_CHUNK_SIZE as u64);

    C::run(async {
        let vote = VoteOf::<C>::new_committed(1, 1);
        let meta = SnapshotMetaOf::<C> {
            last_log_id: Some(log_id::<C>(1, 1, 5)),
            last_membership: StoredMembershipOf::<C>::default(),
            last_timestamp: Default::default(),
        };
        // One byte more than a chunk, so that the snapshot takes a full chunk and a final one.
        let bytes: Vec<u8> = (0..=DEFAULT_SNAPSHOT_CHUNK_SIZE).map(|i| i as u8).collect();
        let snapshot = SnapshotOf::<C, Cursor<Vec<u8>>> {
            meta: meta.clone(),
            snapshot: Cursor::new(bytes.clone()),
        };

        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorder = ChunkRecorder {
            vote,
            requests: requests.clone(),
            stop_after: None,
        };
        let mut network = recorder.into_v2::<Cursor<Vec<u8>>>();
        let cancel = std::future::pending::<ReplicationClosed>();
        let option = RPCOption::new(Duration::from_secs(5));
        assert_eq!(None, option.snapshot_chunk_size());

        let response = network.full_snapshot(vote, snapshot, cancel, option).await.unwrap();
        assert_eq!(vote, response.vote);

        let requests = requests.lock().unwrap();
        let sent: Vec<_> = requests.iter().map(|req| (req.offset, req.data.len(), req.done)).collect();
        let full = DEFAULT_SNAPSHOT_CHUNK_SIZE;
        assert_eq!(vec![(0, full, false), (full as u64, 1, true)], sent);

        let snapshot_id = requests[0].meta.snapshot_id.clone();
        let wire_meta = SnapshotMeta::new(meta, snapshot_id);
        for req in requests.iter() {
            assert_eq!(vote, req.vote);
            assert_eq!(wire_meta, req.meta);
        }

        let received = requests.iter().flat_map(|req| req.data.iter().copied()).collect::<Vec<_>>();
        assert!(received == bytes, "the chunks hold the exact snapshot bytes");
    });
}

/// The chunks hold the bytes before the end position, and only the last one is final: an empty
/// snapshot is one empty final chunk, and bytes past the end position are not sent.
#[test]
fn send_snapshot_sends_the_bytes_before_the_end_position() {
    let full = DEFAULT_SNAPSHOT_CHUNK_SIZE;
    // The bytes the source holds, its end position, and the chunks sent.
    let cases: Vec<(usize, u64, Vec<Chunk>)> = vec![
        (0, 0, vec![(0, 0, true)]),
        (full, full as u64, vec![(0, full, true)]),
        (2 * full, 2 * full as u64, vec![
            (0, full, false),
            (full as u64, full, true),
        ]),
        (10, 4, vec![(0, 4, true)]),
    ];

    C::run(async {
        for (data_len, end, want) in cases {
            let source = TestSource::new(data_len, end, None);
            let (result, sent) = send(source, std::future::pending(), None).await;

            assert!(result.is_ok(), "data_len: {data_len}, end: {end}: {result:?}");
            assert_eq!(want, sent, "data_len: {data_len}, end: {end}");
        }
    });
}

/// A source that ends before its end position fails the transfer with a local storage error,
/// before it sends a chunk that cannot be read in full.
#[test]
fn send_snapshot_fails_on_a_source_that_ends_early() {
    let full = DEFAULT_SNAPSHOT_CHUNK_SIZE;
    // The bytes the source holds, its end position, and the chunks sent before the failure.
    let cases: Vec<(usize, u64, Vec<Chunk>)> = vec![
        (0, 1, vec![]),
        (4, 10, vec![]),
        (full, full as u64 + 1, vec![(0, full, false)]),
    ];

    C::run(async {
        for (data_len, end, want) in cases {
            let source = TestSource::new(data_len, end, None);
            let (result, sent) = send(source, std::future::pending(), None).await;

            let Err(StreamingError::StorageError(err)) = result else {
                panic!("data_len: {data_len}, end: {end}: want a storage error, got {result:?}");
            };
            let msg = format!("snapshot data ends at byte {data_len}, before its end position {end}");
            assert!(err.to_string().contains(&msg), "{err}");
            assert_eq!(want, sent, "data_len: {data_len}, end: {end}");
        }
    });
}

/// A canceled transfer returns while a seek or read of the snapshot data is still waiting.
#[test]
fn send_snapshot_returns_on_cancel_during_stalled_local_io() {
    C::run(async {
        for stall in [Stall::Seek, Stall::Read] {
            let cancel = async {
                C::sleep(Duration::from_millis(10)).await;
                ReplicationClosed::new("canceled by the test")
            };
            let (result, sent) = send(TestSource::new(4, 4, Some(stall)), cancel, None).await;

            let closed = ReplicationClosed::new("canceled by the test");
            assert_eq!(Some(StreamingError::Closed(closed)), result.err(), "stall: {stall:?}");
            assert_eq!(Vec::<Chunk>::new(), sent, "stall: {stall:?}");
        }
    });
}

/// A fatal error of the target, which has stopped, ends the transfer with `Unreachable`, which
/// keeps the error as its cause, so that the caller backs off instead of resending the chunk. The
/// chunks acknowledged before it advance the transfer.
#[test]
fn send_snapshot_returns_unreachable_on_a_fatal_error_of_the_target() {
    let full = DEFAULT_SNAPSHOT_CHUNK_SIZE;
    let source_len = 3 * full;
    // The chunks acknowledged before the fatal error, and the chunks sent.
    let cases: Vec<(usize, Vec<Chunk>)> = vec![
        (0, vec![(0, full, false)]),
        (1, vec![(0, full, false), (full as u64, full, false)]),
        (2, vec![
            (0, full, false),
            (full as u64, full, false),
            (2 * full as u64, full, true),
        ]),
    ];

    C::run(async {
        for (acks, want) in cases {
            let source = TestSource::new(source_len, source_len as u64, None);
            let (result, sent) = send(source, std::future::pending(), Some(acks)).await;

            let Err(StreamingError::Unreachable(err)) = result else {
                panic!("acks: {acks}: want an unreachable error, got {result:?}");
            };
            assert!(err.to_string().contains("raft stopped"), "acks: {acks}: {err}");
            assert_eq!(want, sent, "acks: {acks}");
        }
    });
}
