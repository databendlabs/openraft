use crate::engine::Command;
use crate::engine::command::Condition;
use crate::engine::command::Respond;
use crate::engine::command::ValueSender;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::raft_state::IOId;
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
