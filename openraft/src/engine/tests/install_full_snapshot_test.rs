use std::time::Duration;

use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::Vote;
use crate::core::sm;
use crate::engine::Command;
use crate::engine::Condition;
use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::Respond;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::raft::SnapshotResponse;
use crate::raft_state::IOId;
use crate::raft_state::io_state::log_io_id::LogIOId;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::SnapshotOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::vote::raft_vote::RaftVoteExt;

fn m12() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2}], [])
}

fn m1234() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2,3,4}], [])
}

fn eng() -> Engine<UTConfig> {
    let mut eng: Engine<UTConfig> = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.state.vote.update(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(4, 1),
    );
    let committed = log_id(3, 1, 5);
    eng.state.apply_progress_mut().accept(committed);
    eng.state.log_ids = LogIdList::new(None, vec![
        //
        log_id(2, 1, 4),
        log_id(3, 1, 5),
        log_id(4, 1, 8),
    ]);
    let local = eng.state.log_ids.get(committed.index());
    assert_eq!(Some(committed), local, "the committed entry is in the local log");
    eng.state.snapshot_meta = SnapshotMetaOf::<UTConfig> {
        last_log_id: Some(log_id(2, 1, 2)),
        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m12()),
        last_timestamp: Default::default(),
    };
    eng.state.server_state = eng.calc_server_state();

    eng
}

#[test]
fn test_skipped_snapshot_advances_log_io_after_leader_change() -> anyhow::Result<()> {
    let mut eng = eng();
    let leader_vote = Vote::new_committed(5, 2);
    let snapshot_log_id = log_id(2, 1, 2);
    let (tx, _rx) = UTConfig::<()>::oneshot();

    eng.handle_install_full_snapshot(
        leader_vote,
        SnapshotOf::<UTConfig, ()> {
            meta: SnapshotMetaOf::<UTConfig> {
                last_log_id: Some(snapshot_log_id),
                last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m1234()),
                last_timestamp: Default::default(),
            },
            snapshot: (),
        },
        tx,
    );

    assert_eq!(
        SnapshotMetaOf::<UTConfig> {
            last_log_id: Some(log_id(2, 1, 2)),
            last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m12()),
            last_timestamp: Default::default(),
        },
        eng.state.snapshot_meta
    );

    let vote_io = IOId::new(&leader_vote);
    let io_id = IOId::new_log_io(leader_vote.to_committed(), Some(snapshot_log_id));
    let accepted = eng.state.accepted_log_io();
    assert_eq!(Some(&io_id), accepted);
    let (dummy_tx, _rx) = UTConfig::<()>::oneshot();
    let commands = eng.output.take_commands();
    assert_eq!(
        vec![
            Command::FailPendingReads,
            Command::SaveVote { vote: leader_vote },
            Command::UpdateIOProgress {
                when: Some(Condition::IOFlushed { io_id: vote_io }),
                io_id: io_id.clone(),
            },
            Command::Respond {
                when: Some(Condition::IOFlushed { io_id }),
                resp: Respond::new(SnapshotResponse::new(leader_vote), dummy_tx),
            },
        ],
        commands
    );

    Ok(())
}

#[test]
fn test_install_snapshot_waits_for_installing_vote_to_flush() {
    let mut eng = eng();
    let leader_vote = Vote::new_committed(5, 2);
    let snapshot_log_id = log_id(4, 1, 6);
    let (tx, _rx) = UTConfig::<()>::oneshot();

    tracing::info!(%leader_vote, %snapshot_log_id, "Accept a snapshot from a new leader");
    eng.handle_install_full_snapshot(
        leader_vote,
        SnapshotOf::<UTConfig, ()> {
            meta: SnapshotMetaOf::<UTConfig> {
                last_log_id: Some(snapshot_log_id),
                last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m1234()),
                last_timestamp: Default::default(),
            },
            snapshot: (),
        },
        tx,
    );

    let vote_io = IOId::new(&leader_vote);
    let commands = eng.output.take_commands();
    let save_vote = commands.iter().position(|cmd| *cmd == Command::SaveVote { vote: leader_vote }).unwrap();
    let install = commands
        .iter()
        .position(|cmd| {
            matches!(cmd, Command::StateMachine {
                command: sm::Command::InstallFullSnapshot { .. }
            })
        })
        .unwrap();
    assert!(save_vote < install);
    let condition = commands[install].condition().unwrap();
    assert_eq!(Condition::IOFlushed { io_id: vote_io.clone() }, condition);

    tracing::info!(%leader_vote, "Submitting the vote is not enough to install the snapshot");
    {
        eng.state.log_progress_mut().submit(vote_io.clone());
        assert!(!condition.is_met(eng.state.io_state()));
    }

    tracing::info!(%leader_vote, "Flushing the vote unblocks installation without flushing any log entries");
    {
        eng.state.log_progress_mut().flush(vote_io);
        assert!(condition.is_met(eng.state.io_state()));
    }
}

#[test]
fn test_handle_install_full_snapshot_no_conflict() -> anyhow::Result<()> {
    // Snapshot will be installed and there are no conflicting logs.
    // The response should be sent after the snapshot is installed.

    let mut eng = eng();

    let curr_vote = *eng.state.vote_ref();
    let log_io = IOId::new_log_io(curr_vote.to_committed(), Some(log_id(4, 1, 8)));
    eng.state.log_progress_mut().accept(log_io.clone());
    eng.state.log_progress_mut().submit(log_io);
    eng.state.apply_progress_mut().submit(log_id(2, 1, 4));

    let (tx, _rx) = UTConfig::<()>::oneshot();

    eng.handle_install_full_snapshot(
        curr_vote,
        SnapshotOf::<UTConfig, ()> {
            meta: SnapshotMetaOf::<UTConfig> {
                last_log_id: Some(log_id(4, 1, 6)),
                last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m1234()),
                last_timestamp: Default::default(),
            },
            snapshot: (),
        },
        tx,
    );

    assert_eq!(
        SnapshotMetaOf::<UTConfig> {
            last_log_id: Some(log_id(4, 1, 6)),
            last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m1234()),
            last_timestamp: Default::default(),
        },
        eng.state.snapshot_meta
    );

    let (dummy_tx, _rx) = UTConfig::<()>::oneshot();
    assert_eq!(
        vec![
            Command::FailPendingReads,
            Command::from(sm::Command::install_full_snapshot(
                SnapshotOf::<UTConfig, ()> {
                    meta: SnapshotMetaOf::<UTConfig> {
                        last_log_id: Some(log_id(4, 1, 6)),
                        last_membership: StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m1234()),
                        last_timestamp: Default::default(),
                    },
                    snapshot: (),
                },
                LogIOId::new(Vote::new(4, 1).to_committed(), Some(log_id(4, 1, 6)))
            )),
            Command::PurgeLog {
                upto: log_id(4, 1, 6),
                can_postpone: true,
            },
            Command::Respond {
                when: Some(Condition::Snapshot::<UTConfig> {
                    log_id: log_id(4, 1, 6)
                }),
                resp: Respond::new(SnapshotResponse::new(curr_vote), dummy_tx),
            },
        ],
        eng.output.take_commands()
    );

    tracing::info!("Wait for snapshot 6 to be submitted before generating another Apply command");
    {
        let command = eng.next_progress_driven_command();
        assert_eq!(None, command);
    }

    tracing::info!("Apply logs 7 through 8 after submitting snapshot 6, while its completion is pending");
    {
        let installed = log_id(4, 1, 6);
        eng.state.apply_progress_mut().submit(installed);
        eng.state.snapshot_progress_mut().submit(installed);
        eng.state.update_local_committed(&Some(log_id(4, 1, 8)));

        let command = eng.next_progress_driven_command();
        let expected = Some(Command::SaveCommittedAndApply {
            already_applied: Some(installed),
            upto: log_id(4, 1, 8),
        });
        assert_eq!(expected, command);

        let flushed = eng.state.io_state().snapshot.flushed();
        assert_eq!(None, flushed);
    }

    Ok(())
}

#[test]
fn test_apply_waits_for_snapshot_without_purge() {
    let mut eng = eng();
    let vote = eng.state.vote_ref().to_committed();
    let log_io = IOId::new_log_io(vote, Some(log_id(4, 1, 8)));
    eng.state.log_progress_mut().accept(log_io.clone());
    eng.state.log_progress_mut().submit(log_io);
    eng.state.apply_progress_mut().submit(log_id(2, 1, 4));
    eng.state.apply_progress_mut().accept(log_id(4, 1, 8));

    tracing::info!("Wait for snapshot 6 to be submitted even though no purge is accepted");
    {
        eng.state.snapshot_progress_mut().accept(log_id(4, 1, 6));
        eng.state.snapshot_meta.last_log_id = Some(log_id(4, 1, 6));
        let purged = eng.state.purge_progress().accepted();
        assert_eq!(None, purged);
        let command = eng.next_progress_driven_command();
        assert_eq!(None, command);
    }
}
