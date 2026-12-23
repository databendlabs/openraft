//! The Raft consensus algorithm, kept apart from storage, state-machine, and network I/O.
//!
//! [`Engine`] decides what to do, and the runtime, [`RaftCore`] through [`RaftRuntime`], does the
//! I/O. On each event, such as a vote request or an election timeout, `Engine` updates its
//! in-memory state and emits [`Command`]s for the I/O that the decision needs. The runtime runs
//! each command against the log store, the state-machine worker, or the network, and reports its
//! completion back to `Engine` as another event.
//!
//! `Engine` decides from two kinds of state:
//!
//! - [`Engine::state`], a [`RaftState`], holds the logical Raft state: the vote, the log ids, the
//!   membership, the snapshot metadata, and the committed log id. `Engine` updates it when it
//!   accepts a change, before the runtime has written the change, so it can run ahead of storage.
//!   Its [`IOState`] tracks how far each kind of I/O has been accepted, submitted, and flushed.
//! - [`Engine::leader`], [`Engine::candidate`], and [`Engine::pre_candidate`] hold the state of an
//!   active role, which is never stored: the replication progress of each target while this node
//!   leads, and the votes granted so far in an election or a Pre-Vote round.
//!
//! For example, on the leader, when a quorum accepts a log entry, `Engine` advances the committed
//! log id in `state` at once. It then emits [`Command::ReplicateCommitted`], so that the runtime
//! tells the other nodes how far they may apply. Once the committed entries have been submitted to
//! the log store, [`Engine::next_progress_driven_command`] returns
//! [`Command::SaveCommittedAndApply`], and the runtime saves the committed log id to the log store
//! and has the state-machine worker apply the entries.
//!
//! ```text
//!                      Runtime         Engine
//!                      |               |
//!  Application ------> + ------------> +      // event: client write, change-membership
//!                      |               |
//!  Timer ------------> + ------------> +      // event: election, heartbeat
//!                      |               |
//!  Storage <---------- + <------------ +      // cmd: AppendEntries, TruncateLog, PurgeLog,
//!                      |               |      //      SaveVote, SaveCommittedAndApply
//!                      |               |
//!  Storage ----------> + ------------> +      // event: I/O flushed, entries applied
//!                      |               |
//!       .------------- + <------------ +      // cmd: Replicate, ReplicateCommitted,
//!       v              |               |      //      ReplicateSnapshot, SendVote
//!  Network ----------> + ------------> +      // event: replication result, vote result
//!                      |               |
//!
//!
//!  ------->: event to Engine
//!  <-------: command to run
//! ```
//!
//! [`RaftCore`]: crate::core::RaftCore
//! [`RaftRuntime`]: crate::runtime::RaftRuntime
//! [`RaftState`]: crate::RaftState
//! [`IOState`]: crate::raft_state::IOState

mod command_kind;
mod command_name;
mod command_scheduler;
mod election_deadline;
mod engine_config;
mod engine_impl;
mod engine_output;
mod entry_stamper;
mod respond_command;
mod stamper;

pub(crate) mod command;
pub(crate) mod handler;
pub(crate) mod leader_log_ids;
pub(crate) mod leader_log_ids_iter;
pub(crate) mod log_id_list;
pub(crate) mod pending_responds;
pub(crate) mod quorum_loss_probe;
pub(crate) mod replication_progress;
pub(crate) mod time_state;

#[cfg(test)]
mod tests {
    mod append_entries_test;
    mod elect_if_due_test;
    mod elect_test;
    mod election_deadline_test;
    mod handle_pre_vote_req_test;
    mod handle_pre_vote_resp_test;
    mod handle_vote_req_test;
    mod handle_vote_resp_test;
    mod initialize_test;
    mod install_full_snapshot_test;
    mod is_removed_leader_test;
    mod leader_access_test;
    mod on_building_snapshot_done_test;
    mod pre_elect_test;
    mod refresh_server_state_test;
    mod startup_test;
    mod timestamp_test;
    mod trigger_purge_log_test;
}
#[cfg(test)]
mod log_id_list_model_prop_test;
#[cfg(test)]
mod log_id_list_prop_test;
#[cfg(test)]
mod log_id_list_test;
#[cfg(any(test, feature = "bench"))]
pub(crate) mod testing;

pub(crate) use command::Command;
pub(crate) use command::Condition;
pub(crate) use command::Respond;
pub(crate) use command::ValueSender;
pub(crate) use command_kind::CommandKind;
pub use command_name::CommandName;
pub use command_name::SMCommandName;
pub(crate) use election_deadline::ElectionDeadline;
pub(crate) use engine_config::EngineConfig;
pub(crate) use engine_impl::Engine;
pub(crate) use engine_output::EngineOutput;
pub(crate) use entry_stamper::EntryStamper;
pub use log_id_list::LogIdList;
pub(crate) use replication_progress::TargetProgress;
pub(crate) use stamper::Stamper;
