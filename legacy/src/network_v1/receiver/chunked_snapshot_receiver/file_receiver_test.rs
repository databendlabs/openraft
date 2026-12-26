use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use futures::Stream;
use openraft::Config;
use openraft::LogState;
use openraft::OptionalSend;
use openraft::Raft;
use openraft::RaftNetworkFactory;
use openraft::RaftSnapshotBuilder;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftStateMachine;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::AtLogPositionOf;
use openraft::type_config::alias::EntryOf;
use openraft::type_config::alias::LogIdOf;
use openraft::type_config::alias::SnapshotMetaOf;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::StoredMembershipOf;
use openraft::type_config::alias::VoteOf;
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::sync::oneshot;

use crate::network_v1::ChunkedSnapshotReceiver;
use crate::network_v1::InstallSnapshotError;
use crate::network_v1::InstallSnapshotRequest;
use crate::network_v1::SnapshotMeta;
use crate::network_v1::SnapshotMismatch;
use crate::network_v1::SnapshotReceiverFactory;

openraft::declare_raft_types!(C: Node = ());

struct FileStateMachine {
    receive_dir: PathBuf,
    installed: Option<(SnapshotMetaOf<C>, Vec<u8>)>,
}

impl SnapshotReceiverFactory<C> for FileStateMachine {
    type SnapshotReceiver = File;

    async fn begin_receiving_snapshot(&mut self) -> io::Result<File> {
        tokio::fs::create_dir_all(&self.receive_dir).await?;
        let file = tempfile::tempfile_in(&self.receive_dir)?;
        Ok(File::from_std(file))
    }
}

impl RaftStateMachine<C> for FileStateMachine {
    type SnapshotData = File;
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> io::Result<AppliedState<C>> {
        let meta = match &self.installed {
            Some((meta, _)) => meta.clone(),
            None => SnapshotMetaOf::<C>::default(),
        };
        let last_applied = meta.last_log_id.map(|log_id| AtLogPositionOf::<C, ()> {
            log_id,
            payload: (),
            timestamp: meta.last_timestamp,
        });
        Ok(AppliedState {
            last_applied,
            last_membership: meta.last_membership.try_into_entry(Default::default())?,
        })
    }

    async fn apply<S>(&mut self, _entries: S) -> io::Result<()>
    where S: Stream<Item = io::Result<EntryResponder<C>>> + Unpin + OptionalSend {
        unreachable!("this follower receives only snapshot chunks")
    }

    async fn get_snapshot_builder(&mut self) -> Self {
        unreachable!("this follower does not build snapshots")
    }

    async fn install_snapshot(&mut self, meta: &SnapshotMetaOf<C>, mut snapshot: File) -> io::Result<()> {
        let mut contents = Vec::new();
        snapshot.read_to_end(&mut contents).await?;
        self.installed = Some((meta.clone(), contents));
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> io::Result<Option<SnapshotOf<C, File>>> {
        Ok(None)
    }
}

impl RaftSnapshotBuilder<C> for FileStateMachine {
    type SnapshotData = File;

    async fn build_snapshot(&mut self) -> io::Result<SnapshotOf<C, File>> {
        unreachable!("this follower does not build snapshots")
    }
}

struct UnusedNetwork;

impl RaftNetworkFactory<C> for UnusedNetwork {
    type Network = Self;

    async fn new_client(&mut self, _target: u64, _node: &()) -> Self {
        unreachable!("this follower does not send RPCs")
    }
}

impl RaftNetworkV2<C> for UnusedNetwork {
    type SnapshotData = File;

    async fn append_entries(
        &mut self,
        _rpc: AppendEntriesRequest<C>,
        _option: RPCOption,
    ) -> Result<AppendResult<C>, RPCError<C>> {
        unreachable!("this follower does not send RPCs")
    }

    async fn vote(&mut self, _rpc: VoteRequest<C>, _option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        unreachable!("this follower does not send RPCs")
    }

    async fn full_snapshot(
        &mut self,
        _vote: VoteOf<C>,
        _snapshot: SnapshotOf<C, File>,
        _cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<C>, StreamingError<C>> {
        unreachable!("this follower does not send RPCs")
    }
}

/// A held `save_vote()` call: the vote it writes, and the sender that lets it finish.
type HeldVoteWrite = (VoteOf<C>, oneshot::Sender<()>);

/// An in-memory log store that can hold the next `save_vote()` call until the test releases it.
///
/// `RaftCore` awaits each vote write, so a held write pauses `RaftCore` where the test chooses.
#[derive(Clone, Default)]
struct GatedLogStore {
    inner: log_mem::LogStore<C>,
    hold_next: Arc<Mutex<Option<oneshot::Sender<HeldVoteWrite>>>>,
}

impl GatedLogStore {
    /// Hold the next `save_vote()` call; the returned receiver gets its vote and its release.
    fn hold_next_vote_write(&self) -> oneshot::Receiver<HeldVoteWrite> {
        let (tx, rx) = oneshot::channel();
        *self.hold_next.lock().unwrap() = Some(tx);
        rx
    }
}

impl RaftLogStorage<C> for GatedLogStore {
    type LogReader = log_mem::LogStore<C>;

    async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error> {
        self.inner.get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.inner.get_log_reader().await
    }

    async fn save_vote(&mut self, vote: &VoteOf<C>) -> Result<(), io::Error> {
        let held = self.hold_next.lock().unwrap().take();
        if let Some(held) = held {
            let (release_tx, release_rx) = oneshot::channel();
            held.send((*vote, release_tx)).unwrap();
            release_rx.await.unwrap();
        }
        self.inner.save_vote(vote).await
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        self.inner.save_committed(committed).await
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<C>>, io::Error> {
        self.inner.read_committed().await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        self.inner.append(entries, callback).await
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        self.inner.truncate_after(last_log_id).await
    }

    async fn purge(&mut self, log_id: LogIdOf<C>) -> Result<(), io::Error> {
        self.inner.purge(log_id).await
    }
}

#[test]
fn fresh_file_receiver_installs_all_chunks_from_the_start() {
    C::run(async {
        let test = async {
            let root = tempfile::tempdir().unwrap().keep();
            let receive_dir = root.join("fresh").join("receiving");
            let config = Config {
                enable_tick: false,
                enable_heartbeat: false,
                enable_elect: false,
                ..Config::default()
            };
            let state_machine = FileStateMachine {
                receive_dir: receive_dir.clone(),
                installed: None,
            };
            let raft = Raft::new(
                2,
                Arc::new(config),
                UnusedNetwork,
                log_mem::LogStore::default(),
                state_machine,
            )
            .await
            .unwrap();
            let meta = SnapshotMetaOf::<C> {
                last_log_id: Some(openraft::testing::log_id::<C>(1, 1, 5)),
                last_membership: StoredMembershipOf::<C>::default(),
                last_timestamp: Default::default(),
            };
            let transfer_meta = SnapshotMeta::new(meta.clone(), "../opaque-peer-id".to_string());
            let chunks = [b"first chunk\0".as_slice(), b"middle chunk\n", b"final chunk"];
            let mut offset = 0;
            let exists = receive_dir.exists();
            assert!(!exists);

            tracing::info!("partial chunks create a fresh receive directory without publishing state");
            for (index, chunk) in chunks.iter().enumerate() {
                let done = index == chunks.len() - 1;
                let request = InstallSnapshotRequest::<C> {
                    vote: VoteOf::<C>::new_committed(1, 1),
                    meta: transfer_meta.clone(),
                    offset,
                    data: chunk.to_vec(),
                    done,
                };
                raft.install_snapshot(request).await.unwrap();
                offset += chunk.len() as u64;
                if !done {
                    let installed =
                        raft.with_state_machine(|sm| Box::pin(async { sm.installed.clone() })).await.unwrap();
                    assert_eq!(None, installed);
                }
            }

            tracing::info!("the final chunk hands the complete readable file to installation");
            {
                let installed = raft.with_state_machine(|sm| Box::pin(async { sm.installed.clone() })).await.unwrap();
                let expected = Some((meta, chunks.concat()));
                assert_eq!(expected, installed);
                let exists = receive_dir.is_dir();
                assert!(exists);
            }
            raft.shutdown().await.unwrap();
            drop(raft);
            std::fs::remove_dir_all(root).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(10), test).await.unwrap();
    });
}

/// A final chunk that ends before the received bytes installs nothing and drops the partial file,
/// so that the sender's restart from offset 0 installs exactly its own bytes.
#[test]
fn final_chunk_ending_before_the_received_bytes_restarts_the_transfer() {
    C::run(async {
        let test = async {
            let root = tempfile::tempdir().unwrap().keep();
            let config = Config {
                enable_tick: false,
                enable_heartbeat: false,
                enable_elect: false,
                ..Config::default()
            };
            let state_machine = FileStateMachine {
                receive_dir: root.join("receiving"),
                installed: None,
            };
            let raft = Raft::new(
                2,
                Arc::new(config),
                UnusedNetwork,
                log_mem::LogStore::default(),
                state_machine,
            )
            .await
            .unwrap();
            let meta = SnapshotMetaOf::<C> {
                last_log_id: Some(openraft::testing::log_id::<C>(1, 1, 5)),
                last_membership: StoredMembershipOf::<C>::default(),
                last_timestamp: Default::default(),
            };
            let request = |offset: u64, data: &[u8], done: bool| InstallSnapshotRequest::<C> {
                vote: VoteOf::<C>::new_committed(1, 1),
                meta: SnapshotMeta::new(meta.clone(), "snapshot-1".to_string()),
                offset,
                data: data.to_vec(),
                done,
            };

            tracing::info!(offset = 6, "receive 19 bytes, then a final chunk that ends at byte 9");
            {
                raft.install_snapshot(request(0, b"first ", false)).await.unwrap();
                raft.install_snapshot(request(6, b"longer second", false)).await.unwrap();
                let res = raft.install_snapshot(request(6, b"end", true)).await;
                let mismatch = SnapshotMismatch {
                    expect: ("snapshot-1", 0).into(),
                    got: ("snapshot-1", 6).into(),
                };
                assert_eq!(Err(RaftError::APIError(mismatch.into())), res);
                let installed = raft.with_state_machine(|sm| Box::pin(async { sm.installed.clone() })).await.unwrap();
                assert_eq!(None, installed);
            }

            tracing::info!("the restart from offset 0 installs only its own bytes");
            {
                raft.install_snapshot(request(0, b"first ", false)).await.unwrap();
                raft.install_snapshot(request(6, b"end", true)).await.unwrap();
                let installed = raft.with_state_machine(|sm| Box::pin(async { sm.installed.clone() })).await.unwrap();
                assert_eq!(Some((meta, b"first end".to_vec())), installed);
            }
            raft.shutdown().await.unwrap();
            drop(raft);
            std::fs::remove_dir_all(root).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(10), test).await.unwrap();
    });
}

/// A transfer is installed with the metadata of its first chunk. A chunk with other metadata under
/// the same transfer id starts a new transfer at offset 0, and is rejected at any other offset
/// before it writes.
#[test]
fn changed_metadata_cannot_continue_a_transfer() {
    C::run(async {
        let test = async {
            let root = tempfile::tempdir().unwrap().keep();
            let config = Config {
                enable_tick: false,
                enable_heartbeat: false,
                enable_elect: false,
                ..Config::default()
            };
            let state_machine = FileStateMachine {
                receive_dir: root.join("receiving"),
                installed: None,
            };
            let raft = Raft::new(
                2,
                Arc::new(config),
                UnusedNetwork,
                log_mem::LogStore::default(),
                state_machine,
            )
            .await
            .unwrap();
            let meta_at = |index| SnapshotMetaOf::<C> {
                last_log_id: Some(openraft::testing::log_id::<C>(1, 1, index)),
                last_membership: StoredMembershipOf::<C>::default(),
                last_timestamp: Default::default(),
            };
            let old_meta = meta_at(5);
            let new_meta = meta_at(7);
            let chunk = |meta: &SnapshotMetaOf<C>, offset: u64, data: &[u8], done: bool| InstallSnapshotRequest::<C> {
                vote: VoteOf::<C>::new_committed(1, 1),
                meta: SnapshotMeta::new(meta.clone(), "transfer-1".to_string()),
                offset,
                data: data.to_vec(),
                done,
            };

            tracing::info!("start a transfer with the old metadata, last log index 5");
            {
                raft.install_snapshot(chunk(&old_meta, 0, b"stale partial data ", false)).await.unwrap();
            }

            tracing::info!("the new metadata at offset 0, same transfer id, starts a new transfer");
            {
                raft.install_snapshot(chunk(&new_meta, 0, b"first ", false)).await.unwrap();
            }

            tracing::info!("a continuation at offset 6 with the old metadata is rejected before it writes");
            {
                let err = raft.install_snapshot(chunk(&old_meta, 6, b"stale chunk and more", true)).await.unwrap_err();
                let mismatch = SnapshotMismatch {
                    expect: ("transfer-1", 0).into(),
                    got: ("transfer-1", 6).into(),
                };
                assert_eq!(
                    RaftError::APIError(InstallSnapshotError::SnapshotMismatch(mismatch)),
                    err
                );
                let installed = raft.with_state_machine(|sm| Box::pin(async { sm.installed.clone() })).await.unwrap();
                assert_eq!(None, installed);
            }

            tracing::info!("the final chunk installs the new metadata with only the new transfer's bytes");
            {
                raft.install_snapshot(chunk(&new_meta, 6, b"chunk", true)).await.unwrap();
                let installed = raft.with_state_machine(|sm| Box::pin(async { sm.installed.clone() })).await.unwrap();
                assert_eq!(Some((new_meta, b"first chunk".to_vec())), installed);
            }
            raft.shutdown().await.unwrap();
            drop(raft);
            std::fs::remove_dir_all(root).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(10), test).await.unwrap();
    });
}

/// The final chunk's reply carries the vote that installation returned, not the one in metrics.
///
/// `RaftCore` publishes metrics once per round, at its start. Here one round flushes the vote of a
/// resent snapshot and the higher vote of an append, so metrics go from the first vote straight to
/// the append's vote: a reply built from metrics never carries the resend's vote.
#[test]
fn final_chunk_replies_with_the_installation_vote_while_metrics_lag() {
    C::run(async {
        let test = async {
            let root = tempfile::tempdir().unwrap().keep();
            let config = Config {
                enable_tick: false,
                enable_heartbeat: false,
                enable_elect: false,
                ..Config::default()
            };
            let state_machine = FileStateMachine {
                receive_dir: root.join("receiving"),
                installed: None,
            };
            let log_store = GatedLogStore::default();
            let raft = Raft::new(2, Arc::new(config), UnusedNetwork, log_store.clone(), state_machine).await.unwrap();

            let last_log_id = openraft::testing::log_id::<C>(1, 1, 5);
            let meta = SnapshotMetaOf::<C> {
                last_log_id: Some(last_log_id),
                last_membership: StoredMembershipOf::<C>::default(),
                last_timestamp: Default::default(),
            };
            let final_chunk = |vote: VoteOf<C>| InstallSnapshotRequest::<C> {
                vote,
                meta: SnapshotMeta::new(meta.clone(), "snapshot-1".to_string()),
                offset: 0,
                data: b"snapshot data".to_vec(),
                done: true,
            };
            let first_vote = VoteOf::<C>::new_committed(1, 1);
            let resend_vote = VoteOf::<C>::new_committed(2, 1);
            let append_vote = VoteOf::<C>::new_committed(3, 1);

            tracing::info!(
                vote = display(&first_vote),
                "install the snapshot, so that a resend installs nothing"
            );
            {
                let resp = raft.install_snapshot(final_chunk(first_vote)).await.unwrap();
                assert_eq!(first_vote, resp.vote);
                raft.wait(Some(Duration::from_secs(5)))
                    .metrics(
                        |m| m.vote == first_vote && m.snapshot == Some(last_log_id),
                        "the installed vote and snapshot are published",
                    )
                    .await
                    .unwrap();
            }

            tracing::info!(
                vote = display(&resend_vote),
                "a new leader resends the snapshot; hold its vote write to pause RaftCore in this round"
            );
            let (resend, release_resend) = {
                let held = log_store.hold_next_vote_write();
                let resend = tokio::spawn({
                    let raft = raft.clone();
                    let req = final_chunk(resend_vote);
                    async move { raft.install_snapshot(req).await }
                });
                let (vote, release) = held.await.unwrap();
                assert_eq!(resend_vote, vote);
                (resend, release)
            };

            tracing::info!(
                vote = display(&append_vote),
                "queue a higher-vote append for the paused round, so that the round flushes both votes"
            );
            let mut append = Box::pin(raft.append_entries(AppendEntriesRequest {
                vote: append_vote,
                prev_log_id: Some(last_log_id),
                entries: vec![],
                leader_commit: None,
            }));
            {
                let polled = futures::poll!(&mut append);
                assert!(polled.is_pending());
                release_resend.send(()).unwrap();
            }

            tracing::info!(
                vote = display(&resend_vote),
                "the resend's reply carries the vote that installation returned"
            );
            {
                let resp = resend.await.unwrap().unwrap();
                assert_eq!(resend_vote, resp.vote);
                let res = append.await.unwrap();
                assert_eq!(Ok(Some(last_log_id)), res);
            }
            raft.shutdown().await.unwrap();
            drop(raft);
            std::fs::remove_dir_all(root).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(10), test).await.unwrap();
    });
}
