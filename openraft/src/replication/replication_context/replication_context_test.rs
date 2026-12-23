use std::sync::Arc;

use super::ReplicationContext;
use crate::Config;
use crate::core::SharedReplicateBatch;
use crate::engine::testing::UTConfig;
use crate::progress::stream_id::StreamId;
use crate::storage::IOCompletionSender;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::VoteOf;
use crate::vote::raft_vote::RaftVoteExt;

#[test]
fn test_display_and_debug() {
    let (tx_notify, _rx_notify) = UTConfig::<()>::mpsc(1);
    let (_cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
    let (backoff_reset_tx, _backoff_reset_rx) = UTConfig::<()>::watch_channel(());
    let (_probe_tx, quorum_loss_probe_rx) = UTConfig::<()>::watch_channel(None);
    let config = Arc::new(Config::default());

    let context = ReplicationContext::<UTConfig> {
        id: 1,
        target: 2,
        leader_vote: VoteOf::<UTConfig>::new_committed(1, 1).to_committed(),
        stream_id: StreamId::new(3),
        config: config.clone(),
        tx_notify,
        local_io_completion_tx: IOCompletionSender::channel().0,
        cancel_rx,
        backoff_reset_tx,
        replicate_batch: SharedReplicateBatch::new(),
        quorum_loss_probe_rx,
    };

    assert_eq!("{id: 1, target: 2, StreamId(3)}", context.to_string());
    assert_eq!(
        format!(
            "ReplicationContext {{ id: 1, target: 2, session_id: {:?}, config: {:?}, .. }}",
            StreamId::new(3),
            config
        ),
        format!("{:?}", context)
    );
}
