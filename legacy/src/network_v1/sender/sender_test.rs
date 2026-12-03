use std::io::Cursor;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use openraft::Config;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::ReplicationClosed;
use openraft::network::RPCOption;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::SnapshotMetaOf;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::StoredMembershipOf;
use openraft::type_config::alias::VoteOf;

use super::DEFAULT_SNAPSHOT_CHUNK_SIZE;
use crate::network_v1::AppendEntriesResponse;
use crate::network_v1::InstallSnapshotError;
use crate::network_v1::InstallSnapshotRequest;
use crate::network_v1::InstallSnapshotResponse;
use crate::network_v1::RaftNetwork;
use crate::network_v1::SnapshotMeta;
use crate::testing::TestConfig as C;

/// Records every snapshot chunk and answers it with the leader's vote.
struct ChunkRecorder {
    vote: VoteOf<C>,
    requests: Arc<Mutex<Vec<InstallSnapshotRequest<C>>>>,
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
        self.requests.lock().unwrap().push(rpc);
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
