use std::time::Duration;

use maplit::btreemap;
use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::Vote;
use crate::batch::Batch;
use crate::core::ServerState;
use crate::engine::Command;
use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::entry::RaftEntry;
use crate::errors::EmptyMembership;
use crate::errors::InitializeError;
use crate::errors::MembershipError;
use crate::errors::NodeNotFound;
use crate::errors::NotAllowed;
use crate::errors::NotInMembers;
use crate::errors::Operation;
use crate::raft_state::IOId;
use crate::raft_state::LogStateReader;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::utime::Leased;
use crate::vote::raft_vote::RaftVoteExt;

#[test]
fn test_initialize_single_node() -> anyhow::Result<()> {
    let eng = || {
        let mut eng = Engine::<UTConfig>::testing_default(0);
        eng.state.enable_validation(false); // Disable validation for incomplete state

        eng.state.server_state = eng.calc_server_state();
        eng
    };

    let m1 = || Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1}], []);

    tracing::info!("--- ok: init empty node 1 with membership(1,2)");
    tracing::info!("--- expect OK result, check output commands and state changes");
    {
        let mut eng = eng();
        eng.config.id = 1;

        // The first log id uses the node's own id as leader
        let log_id0 = log_id(0, 1, 0);

        eng.initialize(m1())?;

        assert_eq!(Some(log_id0), eng.state.get_log_id(0));
        assert_eq!(None, eng.state.get_log_id(1));
        assert_eq!(Some(&log_id0), eng.state.last_log_id());

        assert_eq!(ServerState::Leader, eng.state.server_state);
        assert_eq!(&m1(), eng.state.membership_state.effective().membership());

        // `RaftCore` responds once this I/O is flushed.
        assert_eq!(
            Some(&IOId::new_log_io(
                Vote::new_with_default_term(1).to_committed(),
                Some(log_id0)
            )),
            eng.state.accepted_log_io()
        );

        assert_eq!(
            vec![
                //
                Command::AppendEntries {
                    committed_vote: Vote::new_with_default_term(1).to_committed(),
                    entries: Batch::of([EntryOf::<UTConfig>::new_membership(log_id(0, 1, 0), m1())]),
                },
            ],
            eng.output.take_commands()
        );
    }
    Ok(())
}

#[test]
fn test_initialize() -> anyhow::Result<()> {
    let eng = || {
        let mut eng = Engine::<UTConfig>::testing_default(0);
        eng.state.enable_validation(false); // Disable validation for incomplete state

        eng.state.server_state = eng.calc_server_state();
        eng
    };

    let m12 = || Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2}], []);

    tracing::info!("--- ok: init empty node 1 with membership(1,2)");
    tracing::info!("--- expect OK result, check output commands and state changes");
    {
        let mut eng = eng();
        eng.config.id = 1;

        // The first log id uses the node's own id as leader
        let log_id0 = log_id(0, 1, 0);

        eng.initialize(m12())?;

        assert_eq!(Some(log_id0), eng.state.get_log_id(0));
        assert_eq!(None, eng.state.get_log_id(1));
        assert_eq!(Some(&log_id0), eng.state.last_log_id());

        assert_eq!(ServerState::Leader, eng.state.server_state);
        assert_eq!(&m12(), eng.state.membership_state.effective().membership());

        // `RaftCore` responds once this I/O is flushed.
        assert_eq!(
            Some(&IOId::new_log_io(
                Vote::new_with_default_term(1).to_committed(),
                Some(log_id0)
            )),
            eng.state.accepted_log_io()
        );

        assert_eq!(
            vec![
                //
                Command::AppendEntries {
                    committed_vote: Vote::new_with_default_term(1).to_committed(),
                    entries: Batch::of([EntryOf::<UTConfig>::new_membership(log_id(0, 1, 0), m12())]),
                },
            ],
            eng.output.take_commands()
        );
    }

    // For error cases, use a pre-existing log with arbitrary log ID
    let existing_log_id = log_id(0, 0, 0);

    tracing::info!("--- not allowed because of last_log_id");
    {
        let mut eng = eng();
        eng.state.log_ids = LogIdList::new(None, vec![existing_log_id]);
        let before = (*eng.state).clone();

        assert_eq!(
            Err(InitializeError::NotAllowed(NotAllowed {
                last_log_id: Some(existing_log_id),
                vote: Vote::new(0, 0),
            })),
            eng.initialize(m12())
        );
        assert_eq!(before, *eng.state);
        let commands = eng.output.take_commands();
        assert_eq!(Vec::<Command<UTConfig>>::new(), commands);
    }

    tracing::info!("--- not allowed because of vote");
    {
        let mut eng = eng();
        eng.state.vote = Leased::new(UTConfig::<()>::now(), Duration::from_millis(500), Vote::new(1, 1));
        let before = (*eng.state).clone();

        assert_eq!(
            Err(InitializeError::NotAllowed(NotAllowed {
                last_log_id: None,
                vote: Vote::new(1, 1),
            })),
            eng.initialize(m12())
        );
        assert_eq!(before, *eng.state);
        let commands = eng.output.take_commands();
        assert_eq!(Vec::<Command<UTConfig>>::new(), commands);
    }

    tracing::info!("--- node id 0 is not in membership");
    {
        let mut eng = eng();

        let result = eng.initialize(m12());
        let expected = Err(InitializeError::NotInMembers(NotInMembers {
            node_id: 0,
            membership: m12(),
        }));
        assert_eq!(expected, result);
        assert_eq!(
            "node 0 has to be able to campaign in the initial membership, as a voter does: \
             Membership { configs: [{1, 2}], nodes: {1: (), 2: ()} }",
            result.unwrap_err().to_string()
        );
        let commands = eng.output.take_commands();
        assert_eq!(Vec::<Command<UTConfig>>::new(), commands);
    }

    tracing::info!("--- initial learner 0 cannot initialize the cluster");
    {
        let mut eng = eng();
        let membership = Membership::new_with_defaults(vec![btreeset! {1,2}], [0]);
        let result = eng.initialize(membership.clone());
        let expected = Err(InitializeError::NotInMembers(NotInMembers { node_id: 0, membership }));
        assert_eq!(expected, result);
        assert_eq!(
            "node 0 has to be able to campaign in the initial membership, as a voter does: \
             Membership { configs: [{1, 2}], nodes: {0: (), 1: (), 2: ()} }",
            result.unwrap_err().to_string()
        );
        let commands = eng.output.take_commands();
        let expected_commands = Vec::<Command<UTConfig>>::new();
        assert_eq!(expected_commands, commands);
        assert_eq!(None, eng.state.accepted_log_io());
    }

    tracing::info!("--- [{{1}}, {{}}] has no quorum; node 1 stays a voter, or NotInMembers fires first");
    {
        let mut eng = eng();
        eng.config.id = 1;
        let membership = Membership::new_with_defaults(vec![btreeset! {1}, btreeset! {}], []);
        let result = eng.initialize(membership);
        let err = MembershipError::from(EmptyMembership {});
        let expected = Err(InitializeError::InvalidMembership(err));
        assert_eq!(expected, result);
        let commands = eng.output.take_commands();
        let expected_commands = Vec::<Command<UTConfig>>::new();
        assert_eq!(expected_commands, commands);
        assert_eq!(None, eng.state.accepted_log_io());
    }

    tracing::info!("--- voter 2 has no node");
    {
        let mut eng = eng();
        eng.config.id = 1;
        let membership = Membership::new_unchecked(vec![btreeset! {1,2}], btreemap! {1=>()});
        let result = eng.initialize(membership);
        let err = MembershipError::from(NodeNotFound::new(2, Operation::None));
        let expected = Err(InitializeError::InvalidMembership(err));
        assert_eq!(expected, result);
        let commands = eng.output.take_commands();
        let expected_commands = Vec::<Command<UTConfig>>::new();
        assert_eq!(expected_commands, commands);
        assert_eq!(None, eng.state.accepted_log_io());
    }

    Ok(())
}
