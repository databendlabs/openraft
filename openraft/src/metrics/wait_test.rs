use std::sync::Arc;
use std::time::Duration;

use futures_util::poll;
use maplit::btreeset;

use crate::Membership;
use crate::RaftMetrics;
use crate::RaftTypeConfig;
use crate::Vote;
use crate::async_runtime::WatchSender;
use crate::core::ServerState;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::engine::testing::run_paused;
use crate::log_id::LogIdOptionExt;
use crate::metrics::Metric;
use crate::metrics::SerdeInstant;
use crate::metrics::Wait;
use crate::metrics::WaitError;
use crate::metrics::testing::MetaVote;
use crate::metrics::testing::MetaVoteConfig;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::NodeIdOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::type_config::alias::VoteOf;
use crate::type_config::alias::WatchSenderOf;
use crate::vote::raft_vote::RaftVoteExt;

/// Test wait for different state changes
#[test]
fn test_wait() {
    run_paused(async {
        {
            // wait for leader
            let (init, w, tx) = init_wait_test::<UTConfig>();

            let h = UTConfig::<()>::spawn(async move {
                UTConfig::<()>::sleep(Duration::from_millis(10)).await;
                let mut update = init.clone();
                update.current_leader = Some(3);
                let rst = tx.send(update);
                assert!(rst.is_ok());
            });
            let got = w.current_leader(3, "leader").await?;
            h.await?;
            assert_eq!(Some(3), got.current_leader);
        }

        tracing::info!("--- wait for applied index 3, then time out waiting for 4 while the sender stays open");
        {
            let (init, w, tx) = init_wait_test::<UTConfig>();

            let mut pending = Box::pin(w.applied_index(Some(3), "log"));
            assert!(poll!(&mut pending).is_pending());

            let mut update = init.clone();
            update.last_log_index = Some(3);
            update.last_applied = Some(log_id(1, 0, 3));
            tx.send(update)?;

            let got = pending.await?;
            let got_least2 = w.applied_index_at_least(Some(2), "log").await?;
            let got_least3 = w.applied_index_at_least(Some(3), "log").await?;
            let got_least4 = w.applied_index_at_least(Some(4), "log").await;

            assert_eq!(Some(3), got.last_log_index);
            assert_eq!(Some(3), got.last_applied.index());
            assert_eq!(Some(3), got_least2.last_log_index);
            assert_eq!(Some(3), got_least2.last_applied.index());
            assert_eq!(Some(3), got_least3.last_log_index);
            assert_eq!(Some(3), got_least3.last_applied.index());

            assert!(
                matches!(&got_least4, Err(WaitError::Timeout(t, _)) if Some(*t) == w.timeout),
                "want Timeout({:?}), got {got_least4:?}",
                w.timeout
            );
        }

        {
            // wait for state
            let (init, w, tx) = init_wait_test::<UTConfig>();

            let h = UTConfig::<()>::spawn(async move {
                UTConfig::<()>::sleep(Duration::from_millis(10)).await;
                let mut update = init.clone();
                update.state = ServerState::Leader;
                let rst = tx.send(update);
                assert!(rst.is_ok());
            });
            let got = w.state(ServerState::Leader, "state").await?;
            h.await?;

            assert_eq!(ServerState::Leader, got.state);
        }

        {
            // wait for members
            let (init, w, tx) = init_wait_test::<UTConfig>();

            let h = UTConfig::<()>::spawn(async move {
                UTConfig::<()>::sleep(Duration::from_millis(10)).await;
                let mut update = init.clone();
                update.membership_config = Arc::new(StoredMembershipOf::<UTConfig>::new(
                    None,
                    Membership::new_with_defaults(vec![btreeset! {1,2}], [3]),
                ));
                let rst = tx.send(update);
                assert!(rst.is_ok());
            });
            let got = w.voter_ids([1, 2], "members").await?;
            h.await?;

            assert_eq!(
                btreeset![1, 2],
                got.membership_config.membership().get_joint_config().first().unwrap().clone()
            );
        }

        tracing::info!("--- wait for snapshot, Ok");
        {
            let (init, w, tx) = init_wait_test::<UTConfig>();

            let h = UTConfig::<()>::spawn(async move {
                UTConfig::<()>::sleep(Duration::from_millis(10)).await;
                let mut update = init.clone();
                update.snapshot = Some(log_id(1, 0, 2));
                let rst = tx.send(update);
                assert!(rst.is_ok());
            });
            let got = w.snapshot(log_id(1, 0, 2), "snapshot").await?;
            h.await?;

            assert_eq!(Some(log_id(1, 0, 2)), got.snapshot);
        }

        tracing::info!("--- wait for snapshot, only index matches: times out while the sender stays open");
        {
            let (init, w, tx) = init_wait_test::<UTConfig>();

            let mut update = init.clone();
            update.snapshot = Some(log_id(3, 0, 2));
            tx.send(update)?;

            let got = w.snapshot(log_id(1, 0, 2), "snapshot").await;
            assert!(
                matches!(&got, Err(WaitError::Timeout(t, _)) if Some(*t) == w.timeout),
                "want Timeout({:?}), got {got:?}",
                w.timeout
            );
        }

        tracing::info!("--- wait for state Follower: times out while the sender `_tx` stays open");
        {
            let (_init, w, _tx) = init_wait_test::<UTConfig>();

            let got = w.state(ServerState::Follower, "timeout").await;
            assert!(
                matches!(&got, Err(WaitError::Timeout(t, _)) if Some(*t) == w.timeout),
                "want Timeout({:?}), got {got:?}",
                w.timeout
            );
        }

        Ok::<(), anyhow::Error>(())
    })
    .unwrap();
}

/// Without a timeout, the wait ends only on the condition or shutdown.
#[test]
fn test_wait_without_timeout() {
    run_paused(async {
        let (init, mut w, tx) = init_wait_test::<UTConfig>();
        w.timeout = None;

        tracing::info!("wait without timeout: returns once the condition is met");
        {
            let h = UTConfig::<()>::spawn(async move {
                UTConfig::<()>::sleep(Duration::from_millis(10)).await;
                let mut update = init.clone();
                update.last_log_index = Some(3);
                update.last_applied = Some(log_id(1, 0, 3));
                let rst = tx.send(update);
                assert!(rst.is_ok());
                tx
            });
            let got = w.applied_index_at_least(Some(3), "applied").await?;
            assert_eq!(Some(3), got.last_applied.index());

            let tx = h.await?;
            drop(tx);
        }

        tracing::info!("wait without timeout: returns ShuttingDown once the sender is dropped");
        {
            let got = w.applied_index_at_least(Some(4), "applied").await;
            assert_eq!(Err(WaitError::ShuttingDown), got.map(|_| ()));
        }

        Ok::<(), anyhow::Error>(())
    })
    .unwrap();
}

#[test]
fn test_wait_log_index() {
    run_paused(async {
        let (init, w, tx) = init_wait_test::<UTConfig>();

        tracing::info!("wait for last log index 3, then time out waiting for 4 while the sender stays open");
        {
            let mut pending = Box::pin(w.log_index(Some(3), "log"));
            assert!(poll!(&mut pending).is_pending());

            let mut update = init.clone();
            update.last_log_index = Some(3);
            tx.send(update)?;

            let got = pending.await?;
            let got_least2 = w.log_index_at_least(Some(2), "log").await?;
            let got_least3 = w.log_index_at_least(Some(3), "log").await?;
            let got_least4 = w.log_index_at_least(Some(4), "log").await;

            assert_eq!(Some(3), got.last_log_index);
            assert_eq!(Some(3), got_least2.last_log_index);
            assert_eq!(Some(3), got_least3.last_log_index);

            assert!(
                matches!(&got_least4, Err(WaitError::Timeout(t, _)) if Some(*t) == w.timeout),
                "want Timeout({:?}), got {got_least4:?}",
                w.timeout
            );
        }

        Ok::<(), anyhow::Error>(())
    })
    .unwrap();
}

/// A wait for a vote compares the commitment too: the committed vote `(1,2)` keeps a wait for the
/// uncommitted `(1,2)` pending until it times out, and ends a wait for the committed one.
#[test]
fn test_wait_vote() {
    run_paused(async {
        let (init, w, tx) = init_wait_test::<UTConfig>();

        tracing::info!("wait for uncommitted vote (1,2): the committed vote arrives, the wait times out");
        {
            let mut pending = Box::pin(w.vote(Vote::new(1, 2), "vote"));
            assert!(poll!(&mut pending).is_pending());

            let mut update = init.clone();
            update.vote = Vote::new_committed(1, 2);
            tx.send(update)?;

            let got = pending.await;
            assert!(
                matches!(&got, Err(WaitError::Timeout(t, _)) if Some(*t) == w.timeout),
                "want Timeout({:?}), got {got:?}",
                w.timeout
            );
        }

        tracing::info!("wait for committed vote (1,2): the reported vote matches");
        {
            let got = w.vote(Vote::new_committed(1, 2), "vote").await?;
            assert_eq!(Vote::new_committed(1, 2), got.vote);
        }

        Ok::<(), anyhow::Error>(())
    })
    .unwrap();
}

/// `eq()` and `ge()` accept a vote that differs from the reported one only in a field of the custom
/// vote type, and return the reported metrics. With a zero timeout, each wait checks the metrics
/// already in the channel once.
#[test]
fn test_wait_vote_ignores_custom_vote_fields() {
    MetaVoteConfig::run(async {
        let mut metrics = RaftMetrics::<MetaVoteConfig>::new_initial(1);
        metrics.vote = MetaVote::new(2, 1, true, 7);

        let (_tx, rx) = MetaVoteConfig::watch_channel(metrics.clone());
        let w = Wait {
            timeout: Some(Duration::ZERO),
            rx,
        };

        let want = MetaVote::new(2, 1, true, 8);
        assert_eq!(Ok(metrics.clone()), w.eq(Metric::Vote(want.clone()), "vote").await);
        assert_eq!(Ok(metrics.clone()), w.ge(Metric::Vote(want.clone()), "vote").await);
        assert_eq!(Ok(metrics), w.vote(want, "vote").await);
    });
}

/// `leader_with_quorum_acked()` accepts any quorum acknowledgement with `at_least = None`, and with
/// `Some(at_least)` only one at or after `at_least`. Each report is sent while its wait is pending,
/// and the next is sent only after the wait returned, so each wait can only return the report that
/// was sent for it.
#[test]
fn test_wait_leader_with_quorum_acked() {
    run_paused(async {
        let (init, mut w, tx) = init_wait_test::<UTConfig>();
        w.timeout = None;
        let first_acked = UTConfig::<()>::now();
        let second_acked = first_acked + Duration::from_millis(10);
        let mut update = init.clone();

        tracing::info!("any quorum ack: a learner without a quorum ack keeps the wait pending");
        {
            let mut pending = Box::pin(w.leader_with_quorum_acked(None, "any quorum ack"));
            assert!(poll!(&mut pending).is_pending());

            update.state = ServerState::Leader;
            update.last_quorum_acked = Some(SerdeInstant::new(first_acked));
            tx.send(update.clone())?;

            let got = pending.await?;
            assert_eq!(
                (ServerState::Leader, Some(SerdeInstant::new(first_acked))),
                (got.state, got.last_quorum_acked)
            );
        }

        tracing::info!("at least second_acked: the older first_acked keeps the wait pending, second_acked ends it");
        {
            let mut pending = Box::pin(w.leader_with_quorum_acked(Some(second_acked), "newer quorum ack"));
            assert!(poll!(&mut pending).is_pending());

            update.last_quorum_acked = Some(SerdeInstant::new(second_acked));
            tx.send(update.clone())?;

            let got = pending.await?;
            assert_eq!(
                (ServerState::Leader, Some(SerdeInstant::new(second_acked))),
                (got.state, got.last_quorum_acked)
            );
        }

        Ok::<(), anyhow::Error>(())
    })
    .unwrap();
}

#[test]
fn test_wait_purged() {
    run_paused(async {
        let (init, w, tx) = init_wait_test::<UTConfig>();

        let h = UTConfig::<()>::spawn(async move {
            UTConfig::<()>::sleep(Duration::from_millis(10)).await;
            let mut update = init.clone();
            update.purged = Some(log_id(1, 2, 3));
            let rst = tx.send(update);
            assert!(rst.is_ok());
        });
        let got = w.purged(Some(log_id(1, 2, 3)), "purged").await?;
        h.await?;
        assert_eq!(Some(log_id(1, 2, 3)), got.purged);

        Ok::<(), anyhow::Error>(())
    })
    .unwrap();
}

#[test]
fn test_wait_committed_index() {
    run_paused(async {
        let (init, w, tx) = init_wait_test::<UTConfig>();

        tracing::info!("wait for committed index 3, then time out waiting for 4 while the sender stays open");
        {
            let mut pending = Box::pin(w.committed_index(Some(3), "committed"));
            assert!(poll!(&mut pending).is_pending());

            let mut update = init.clone();
            update.local_committed = Some(log_id(1, 0, 3));
            tx.send(update)?;

            let got = pending.await?;
            let got_least2 = w.committed_index_at_least(Some(2), "committed").await?;
            let got_least3 = w.committed_index_at_least(Some(3), "committed").await?;
            let got_least4 = w.committed_index_at_least(Some(4), "committed").await;

            assert_eq!(Some(3), got.local_committed.index());
            assert_eq!(Some(3), got_least2.local_committed.index());
            assert_eq!(Some(3), got_least3.local_committed.index());

            assert!(
                matches!(&got_least4, Err(WaitError::Timeout(t, _)) if Some(*t) == w.timeout),
                "want Timeout({:?}), got {got_least4:?}",
                w.timeout
            );
        }

        Ok::<(), anyhow::Error>(())
    })
    .unwrap();
}

pub(crate) type InitResult<C> = (RaftMetrics<C>, Wait<C>, WatchSenderOf<C, RaftMetrics<C>>);

/// Build a initial state for testing of Wait:
/// Returns init metrics, Wait, and the tx to send an updated metrics.
fn init_wait_test<C>() -> InitResult<C>
where C: RaftTypeConfig<NodeId = u64> {
    #[allow(deprecated)]
    let init = RaftMetrics {
        running_state: Ok(()),
        id: NodeIdOf::<C>::default(),
        state: ServerState::Learner,
        current_term: Default::default(),
        vote: VoteOf::<C>::new_with_default_term(0),
        last_log_index: None,
        local_committed: None,
        committed: None,
        cluster_committed: None,
        last_applied: None,
        purged: None,

        #[cfg(feature = "metrics-logids")]
        log_id_list: Default::default(),

        current_leader: None,
        millis_since_quorum_ack: None,
        last_quorum_acked: None,
        last_leader_contact: None,
        membership_config: Arc::new(StoredMembershipOf::<C>::new(None, C::Membership::default())),
        committed_membership_config: Arc::new(StoredMembershipOf::<C>::new(None, C::Membership::default())),
        heartbeat: None,

        snapshot: None,
        replication: None,
    };
    let (tx, rx) = C::watch_channel(init.clone());
    let w = Wait {
        timeout: Some(Duration::from_millis(100)),
        rx,
    };

    (init, w, tx)
}
