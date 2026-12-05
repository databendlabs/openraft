use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::Vote;
use crate::core::ServerState;
use crate::engine::Command;
use crate::engine::Condition;
use crate::engine::Engine;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::raft::VoteResponse;
use crate::raft_state::IOId;
use crate::type_config::OneshotSender;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;

fn m01() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {0,1}], [])
}

/// Make a sample VoteResponse
fn mk_res(granted: bool) -> VoteResponse<UTConfig> {
    VoteResponse::new(Vote::new(2, 1), None, granted)
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.config.id = 0;
    eng.state.vote = Leased::new(UTConfig::<()>::now(), Duration::from_millis(500), Vote::new(2, 1));
    eng.state.server_state = ServerState::Candidate;
    eng.state.membership_state.set_effective(Arc::new(StoredMembershipOf::<UTConfig>::new(
        Some(log_id(1, 1, 1)),
        m01(),
    )));

    eng
}

/// A rejected vote queues its reply until the local vote is flushed, and the reply reaches the
/// request's own receiver.
#[test]
fn test_accept_vote_reject_smaller_vote() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.output.take_commands();

    let (tx, mut rx) = UTConfig::<()>::oneshot();
    let resp = eng.vote_handler().accept_vote(&Vote::new(1, 2), tx, |_state, _err| mk_res(false));

    assert!(resp.is_none());

    let mut commands = eng.output.take_commands();
    assert_eq!(1, commands.len(), "only the reply is queued: {commands:?}");
    let Some(Command::Respond { when, resp: respond }) = commands.pop() else {
        panic!("expected Command::Respond");
    };

    assert_eq!(
        Some(Condition::IOFlushed {
            io_id: IOId::new(&Vote::new(2, 1))
        }),
        when
    );
    assert!(
        (&mut rx).now_or_never().is_none(),
        "the reply is not sent before the command runs"
    );

    respond.send(|notification| panic!("unexpected notification: {notification}"));
    assert_eq!(Some(mk_res(false)), rx.now_or_never().and_then(Result::ok));

    Ok(())
}

/// An accepted vote saves the vote and returns the request's sender, which reaches the request's
/// own receiver.
#[test]
fn test_accept_vote_granted_greater_vote() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.output.take_commands();

    let (tx, rx) = UTConfig::<()>::oneshot();
    let resp = eng.vote_handler().accept_vote(&Vote::new(3, 3), tx, |_state, _err| mk_res(false));

    assert_eq!(
        vec![Command::FailPendingReads, Command::SaveVote { vote: Vote::new(3, 3) },],
        eng.output.take_commands()
    );

    let tx = resp.expect("an accepted vote returns the request's sender");
    tx.send(mk_res(true)).expect("the request's receiver is alive");
    assert_eq!(Some(mk_res(true)), rx.now_or_never().and_then(Result::ok));

    Ok(())
}
