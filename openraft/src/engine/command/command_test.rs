use crate::batch::Batch;
use crate::core::notification::Notification;
use crate::engine::Command;
use crate::engine::command::Condition;
use crate::engine::command::Respond;
use crate::engine::command::ValueSender;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::progress::inflight_id::InflightId;
use crate::raft_state::IOId;
use crate::replication::ReplicationSessionId;
use crate::replication::replicate::Replicate;
use crate::testing::blank_ent;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::VoteOf;
use crate::vote::raft_vote::RaftVoteExt;

#[test]
fn test_condition_display() {
    let vote = VoteOf::<UTConfig>::new_committed(1, 2).to_committed();
    let io_id = IOId::new_log_io(vote, Some(log_id(1, 2, 3)));
    let cond = Condition::<UTConfig>::IOFlushed { io_id };
    assert_eq!("IOFlushed >= (by:<T1-N2:Q>, T1-N2.3)", cond.to_string());

    let cond = Condition::<UTConfig>::LogFlushed {
        log_id: log_id(1, 2, 3),
    };
    assert_eq!("LogFlushed >= T1-N2.3", cond.to_string());

    let cond = Condition::<UTConfig>::Applied {
        log_id: log_id(1, 2, 3),
    };
    assert_eq!("Applied >= T1-N2.3", cond.to_string());

    let cond = Condition::<UTConfig>::Snapshot {
        log_id: log_id(1, 2, 3),
    };
    assert_eq!("Snapshot >= T1-N2.3", cond.to_string());
}

#[test]
fn test_respond_display() {
    let (tx, _rx) = UTConfig::<()>::oneshot();
    let respond = Respond::<UTConfig>::Initialize(ValueSender::new(Ok(()), tx));
    assert_eq!("Initialize Ok(())", respond.to_string());

    let (tx, _rx) = UTConfig::<()>::oneshot();
    let respond = Respond::<UTConfig>::AppendEntries(ValueSender::new(Ok(Some(log_id(1, 2, 3))), tx));
    assert_eq!("AppendEntries Ok(T1-N2.3)", respond.to_string());
}

#[test]
fn test_value_sender_debug() {
    let (tx, _rx) = UTConfig::<()>::oneshot();
    let sender = ValueSender::<UTConfig, u64>::new(5, tx);
    assert_eq!("ValueSender { value: 5 }", format!("{:?}", sender));
}

/// `TruncateLog` names its boundary `after`: the log at it is kept, and the logs after it are
/// deleted. `Debug` shows the same text as `Display`.
#[test]
fn test_truncate_log_display() {
    let cmd = Command::<UTConfig>::TruncateLog {
        after: Some(log_id(2, 1, 3)),
    };
    assert_eq!("TruncateLog: after: T2-N1.3", cmd.to_string());
    assert_eq!(cmd.to_string(), format!("{:?}", cmd));

    let cmd = Command::<UTConfig>::TruncateLog { after: None };
    assert_eq!("TruncateLog: after: None", cmd.to_string());
    assert_eq!(cmd.to_string(), format!("{:?}", cmd));
}

/// Two commands of a variant differ when one of their fields does. The engine tests compare
/// the commands that an engine emits, so a comparison that skipped a field would let them pass
/// on a wrong command.
#[test]
fn test_command_eq_compares_every_field() {
    type C = UTConfig;
    let vote = |term| VoteOf::<C>::new_committed(term, 1).to_committed();
    let io_id = || IOId::new_log_io(vote(1), Some(log_id(1, 1, 1)));
    let entries = || Batch::of([blank_ent::<C>(1, 1, 1)]);
    let snapshot_at = |index| {
        Some(Condition::<C>::Snapshot {
            log_id: log_id(1, 1, index),
        })
    };
    let respond = |index| {
        let (tx, _rx) = C::oneshot();
        Respond::<C>::AppendEntries(ValueSender::new(Ok(Some(log_id(1, 1, index))), tx))
    };
    let purged = || Notification::<C>::LogPurged { upto: log_id(1, 1, 1) };

    // Each pair differs only in the field that its variant compares first.
    #[rustfmt::skip]
    let pairs: Vec<(Command<C>, Command<C>)> = vec![
        (Command::UpdateIOProgress { when: None, io_id: io_id() },
         Command::UpdateIOProgress { when: snapshot_at(1), io_id: io_id() }),
        (Command::AppendEntries { committed_vote: vote(1), entries: entries() },
         Command::AppendEntries { committed_vote: vote(2), entries: entries() }),
        (Command::BroadcastHeartbeat { session_id: ReplicationSessionId::new(vote(1), None), bypass_min_interval: false },
         Command::BroadcastHeartbeat { session_id: ReplicationSessionId::new(vote(2), None), bypass_min_interval: false }),
        (Command::SaveCommittedAndApply { already_applied: None, upto: log_id(1, 1, 2) },
         Command::SaveCommittedAndApply { already_applied: Some(log_id(1, 1, 1)), upto: log_id(1, 1, 2) }),
        (Command::Replicate { target: 2, req: Replicate::new_logs_since(None, InflightId::new(1)) },
         Command::Replicate { target: 3, req: Replicate::new_logs_since(None, InflightId::new(1)) }),
        (Command::ClearReplicate { target: 2, inflight_id: InflightId::new(1) },
         Command::ClearReplicate { target: 3, inflight_id: InflightId::new(1) }),
        (Command::RebuildReplicationStreams { leader_vote: vote(1), targets: vec![], close_old_streams: false },
         Command::RebuildReplicationStreams { leader_vote: vote(2), targets: vec![], close_old_streams: false }),
        (Command::PurgeLog { upto: log_id(1, 1, 1), can_postpone: false },
         Command::PurgeLog { upto: log_id(1, 1, 2), can_postpone: false }),
        (Command::Respond { when: None, resp: respond(1) },
         Command::Respond { when: None, resp: respond(2) }),
        (Command::ReplicateSnapshot { leader_vote: vote(1), target: 2, inflight_id: InflightId::new(1) },
         Command::ReplicateSnapshot { leader_vote: vote(2), target: 2, inflight_id: InflightId::new(1) }),
        (Command::SendNotification { when: None, notification: purged() },
         Command::SendNotification { when: snapshot_at(1), notification: purged() }),
    ];
    for (a, b) in pairs {
        assert_ne!(a, b);
    }

    let notify = || Command::<C>::SendNotification {
        when: snapshot_at(1),
        notification: purged(),
    };
    assert_eq!(notify(), notify());
}
