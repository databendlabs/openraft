//! Fault gates around existing unary HTTP adapters, including complete snapshot transfers, and
//! around streamed AppendEntries.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;

use futures::Stream;
use futures::StreamExt;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::alias::SnapshotOf;
use openraft::alias::VoteOf;
use openraft::base::BoxFuture;
use openraft::base::BoxStream;
use openraft::entry::RaftEntry;
use openraft::errors::RPCError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;

use crate::faults::Faults;
use crate::write_trace;

pub(crate) struct Factory<F> {
    inner: F,
    faults: Arc<Faults>,
}

pub(crate) struct Network<N> {
    inner: N,
    target: String,
    faults: Arc<Faults>,
}

impl<F> Factory<F> {
    pub(crate) fn new(inner: F, faults: Arc<Faults>) -> Self {
        Self { inner, faults }
    }
}

impl<C, F> RaftNetworkFactory<C> for Factory<F>
where
    C: RaftTypeConfig,
    F: RaftNetworkFactory<C>,
    F::Network: RaftNetworkV2<C>,
{
    type Network = Network<F::Network>;

    async fn new_client(&mut self, target: C::NodeId, node: &C::Node) -> Self::Network {
        let id = target.to_string();
        let inner = self.inner.new_client(target, node).await;
        Network {
            inner,
            target: id,
            faults: self.faults.clone(),
        }
    }
}

impl<C, N> RaftNetworkV2<C> for Network<N>
where
    C: RaftTypeConfig,
    N: RaftNetworkV2<C>,
{
    type SnapshotData = N::SnapshotData;

    /// Forward the stream to the inner network. Each request's `replicate` step runs from when the
    /// inner network takes it to when its answer arrives, one answer per request, in order. A
    /// partition of the link at any time since the stream opened fails it, as it fails a request
    /// in flight.
    fn stream_append<'s, S>(
        &'s mut self,
        input: S,
        option: RPCOption,
    ) -> BoxFuture<'s, Result<BoxStream<'s, Result<AppendResult<C>, RPCError<C>>>, RPCError<C>>>
    where
        S: Stream<Item = AppendEntriesRequest<C>> + OptionalSend + Unpin + 'static,
    {
        let faults = self.faults.clone();
        let target = self.target.clone();
        let generation = faults.generation();

        // The entries of each request taken and when, oldest first, until its answer arrives.
        let sent = Arc::new(Mutex::new(VecDeque::new()));
        let taken = sent.clone();
        let input = input.map(move |request| {
            let entries = write_trace::indexes(&request.entries);
            let start = entries.and(write_trace::now());
            taken.lock().unwrap().push_back((entries, start));
            request
        });

        Box::pin(async move {
            let opening = self.inner.stream_append(input, option);
            let answers = faults.run_since(&target, generation, opening).await.map_err(unavailable::<C>)??;

            let gated = futures::stream::unfold(Some(answers), move |answers| {
                let faults = faults.clone();
                let target = target.clone();
                let sent = sent.clone();
                async move {
                    let mut answers = answers?;
                    let answer = match faults.run_since(&target, generation, answers.next()).await {
                        Ok(answer) => answer?,
                        Err(blocked) => Err(unavailable::<C>(blocked)),
                    };
                    // The answer ends the oldest request's RPC; an error ends every request still
                    // in flight, as it ends a unary request.
                    let ended = {
                        let mut sent = sent.lock().unwrap();
                        let count = if answer.is_ok() { 1.min(sent.len()) } else { sent.len() };
                        sent.drain(..count).collect::<Vec<_>>()
                    };
                    for (entries, start) in ended {
                        if let Some((first, last)) = entries {
                            write_trace::span("replicate", first, last, Some(&target), start);
                        }
                    }
                    let rest = answer.is_ok().then_some(answers);
                    Some((answer, rest))
                }
            });
            let gated: BoxStream<'s, _> = Box::pin(gated);
            Ok(gated)
        })
    }

    async fn append_entries(
        &mut self,
        request: AppendEntriesRequest<C>,
        option: RPCOption,
    ) -> Result<AppendResult<C>, RPCError<C>> {
        let faults = self.faults.clone();
        // A request without entries, such as a heartbeat or a commit update, carries no write.
        let entries = match (request.entries.first(), request.entries.last()) {
            (Some(first), Some(last)) => Some((first.log_id().index(), last.log_id().index())),
            _ => None,
        };
        let start = entries.and(write_trace::now());
        let response = faults.run(&self.target, self.inner.append_entries(request, option)).await;
        if let Some((first, last)) = entries {
            write_trace::span("replicate", first, last, Some(&self.target), start);
        }
        response.map_err(unavailable::<C>)?
    }

    async fn vote(&mut self, request: VoteRequest<C>, option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        let faults = self.faults.clone();
        let response = faults.run(&self.target, self.inner.vote(request, option)).await;
        response.map_err(unavailable::<C>)?
    }

    async fn pre_vote(&mut self, request: VoteRequest<C>, option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        let faults = self.faults.clone();
        let response = faults.run(&self.target, self.inner.pre_vote(request, option)).await;
        response.map_err(unavailable::<C>)?
    }

    async fn transfer_leader(
        &mut self,
        request: TransferLeaderRequest<C>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<C>, RPCError<C>> {
        let faults = self.faults.clone();
        let response = faults.run(&self.target, self.inner.transfer_leader(request, option)).await;
        response.map_err(unavailable::<C>)?
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<C>,
        snapshot: SnapshotOf<C, Self::SnapshotData>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<C>, StreamingError<C>> {
        let faults = self.faults.clone();
        let pending = std::future::pending::<ReplicationClosed>();
        let transfer = self.inner.full_snapshot(vote, snapshot, pending, option);
        tokio::pin!(cancel);
        tokio::select! {
            closed = &mut cancel => Err(StreamingError::Closed(closed)),
            response = faults.run(&self.target, transfer) => response
                .map_err(|error| StreamingError::Unreachable(Unreachable::new(&error)))?,
        }
    }
}

fn unavailable<C>(error: std::io::Error) -> RPCError<C>
where C: RaftTypeConfig {
    RPCError::Unreachable(Unreachable::new(&error))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::io::Cursor;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use raft_kv_log_wal_sm_mem::TypeConfig;

    use super::*;

    struct PendingSnapshot {
        entered: Option<tokio::sync::oneshot::Sender<()>>,
        dropped: Arc<AtomicBool>,
    }

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    impl RaftNetworkV2<TypeConfig> for PendingSnapshot {
        type SnapshotData = Cursor<Vec<u8>>;

        async fn append_entries(
            &mut self,
            _: AppendEntriesRequest<TypeConfig>,
            _: RPCOption,
        ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
            Err(unavailable(io::Error::other("snapshot-only fixture")))
        }

        async fn vote(
            &mut self,
            _: VoteRequest<TypeConfig>,
            _: RPCOption,
        ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
            Err(unavailable(io::Error::other("snapshot-only fixture")))
        }

        async fn full_snapshot(
            &mut self,
            _: VoteOf<TypeConfig>,
            _: SnapshotOf<TypeConfig, Self::SnapshotData>,
            _: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
            _: RPCOption,
        ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
            let _released = DropFlag(self.dropped.clone());
            self.entered.take().expect("one transfer").send(()).unwrap();
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn cancellation_drops_the_complete_inner_snapshot_future() -> io::Result<()> {
        let dropped = Arc::new(AtomicBool::new(false));
        let (entered, started) = tokio::sync::oneshot::channel();
        let inner = PendingSnapshot {
            entered: Some(entered),
            dropped: dropped.clone(),
        };
        let mut network = Network {
            inner,
            target: "2".into(),
            faults: Faults::new(),
        };
        let snapshot = SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> {
            meta: openraft::alias::SnapshotMetaOf::<TypeConfig> {
                last_log_id: None,
                last_membership: Default::default(),
                last_timestamp: Default::default(),
            },
            snapshot: Cursor::new(vec![]),
        };
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let vote = openraft::impls::Vote::new_committed(1, 1);
            let cancel = async move { cancelled.await.expect("cancel signal") };
            network.full_snapshot(vote, snapshot, cancel, RPCOption::new(Duration::from_secs(60))).await
        });
        started.await.map_err(io::Error::other)?;
        let reason = ReplicationClosed::new("cancel stalled response body");
        cancel.send(reason.clone()).unwrap();
        let result = handle.await.map_err(io::Error::other)?;
        let error = result.unwrap_err();
        match error {
            StreamingError::Closed(actual) => assert_eq!(reason, actual),
            error => panic!("unexpected snapshot error: {error}"),
        }
        let released = dropped.load(Ordering::SeqCst);
        assert!(released);
        Ok(())
    }

    /// A stream that takes every request and answers none.
    struct Silent;

    impl RaftNetworkV2<TypeConfig> for Silent {
        type SnapshotData = Cursor<Vec<u8>>;

        fn stream_append<'s, S>(
            &'s mut self,
            input: S,
            _: RPCOption,
        ) -> BoxFuture<
            's,
            Result<BoxStream<'s, Result<AppendResult<TypeConfig>, RPCError<TypeConfig>>>, RPCError<TypeConfig>>,
        >
        where
            S: Stream<Item = AppendEntriesRequest<TypeConfig>> + OptionalSend + Unpin + 'static,
        {
            let answers = input.filter_map(|_| std::future::ready(None));
            let answers: BoxStream<'s, _> = Box::pin(answers.chain(futures::stream::pending()));
            Box::pin(std::future::ready(Ok(answers)))
        }

        async fn append_entries(
            &mut self,
            _: AppendEntriesRequest<TypeConfig>,
            _: RPCOption,
        ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
            Err(unavailable(io::Error::other("stream-only fixture")))
        }

        async fn vote(
            &mut self,
            _: VoteRequest<TypeConfig>,
            _: RPCOption,
        ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
            Err(unavailable(io::Error::other("stream-only fixture")))
        }

        async fn full_snapshot(
            &mut self,
            _: VoteOf<TypeConfig>,
            _: SnapshotOf<TypeConfig, Self::SnapshotData>,
            _: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
            _: RPCOption,
        ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
            Err(StreamingError::Unreachable(Unreachable::new(&io::Error::other(
                "stream-only fixture",
            ))))
        }
    }

    #[tokio::test]
    async fn a_partition_fails_an_open_stream() -> io::Result<()> {
        let faults = Faults::new();
        let mut network = Network {
            inner: Silent,
            target: "2".into(),
            faults: faults.clone(),
        };
        let option = RPCOption::new(Duration::from_secs(60));
        let input = futures::stream::pending::<AppendEntriesRequest<TypeConfig>>();
        let mut answers = network.stream_append(input, option).await.map_err(io::Error::other)?;

        tracing::info!("the stream waits for an answer; cut the link to node 2, then heal it");
        {
            let waiting = futures::FutureExt::now_or_never(answers.next());
            assert!(waiting.is_none(), "no answer yet");
            faults.partition(std::collections::BTreeSet::from(["2".to_string()]));
            faults.partition(std::collections::BTreeSet::new());
        }

        tracing::info!("the stream fails, though the link is healed now, then ends");
        {
            let failed = tokio::time::timeout(Duration::from_secs(5), answers.next()).await?;
            let unreachable = matches!(failed, Some(Err(RPCError::Unreachable(_))));
            assert!(unreachable, "expect an Unreachable error, got {failed:?}");
            let after = answers.next().await;
            assert!(after.is_none(), "the stream ends after its error");
        }
        Ok(())
    }
}
