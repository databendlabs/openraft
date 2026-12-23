use std::fmt;
use std::fmt::Debug;

use display_more::DisplayOptionExt;
use display_more::DisplayResultExt;
use display_more::DisplaySliceExt;

use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::async_runtime::OneshotSender;
use crate::core::notification::Notification;
use crate::core::sm;
use crate::engine::CommandKind;
use crate::engine::CommandName;
use crate::engine::replication_progress::TargetProgress;
use crate::errors::InitializeError;
use crate::progress::inflight_id::InflightId;
use crate::raft::AppendResult;
use crate::raft::SnapshotResponse;
use crate::raft::VoteRequest;
use crate::raft::VoteResponse;
use crate::raft::message::TransferLeaderRequest;
use crate::raft_state::IOId;
use crate::raft_state::IOState;
use crate::replication::ReplicationSessionId;
use crate::replication::replicate::Replicate;
use crate::storage::RaftStateMachine;
use crate::type_config::alias::BatchOf;
use crate::type_config::alias::CommittedVoteOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::OneshotSenderOf;
use crate::type_config::alias::VoteOf;

/// Commands to send to `RaftRuntime` to execute, to update the application state.
pub(crate) enum Command<C, SM = ()>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    /// No actual IO is submitted but need to update io progress.
    ///
    /// For example, when Leader-1 appends log Log-2, then Leader-2 appends log Log-2 again,
    /// the second append does not need to submit to the log store,
    /// but it needs to update the IO progress from `Leader-1,Log-2` to `Leader-2,Log-2`.
    UpdateIOProgress {
        /// This command is not submitted to [`RaftLogStorage`],
        /// thus it cannot be queued in the log store.
        /// Therefore, we need to specify the condition to wait for to run it.
        /// Usually the condition is when the previous log is flushed to disk.
        ///
        /// [`RaftLogStorage`]: crate::storage::RaftLogStorage
        when: Option<Condition<C>>,
        io_id: IOId<C>,
    },

    /// Append a `range` of entries.
    AppendEntries {
        /// The vote of the leader that submits the entries to write.
        ///
        /// The leader could be a local leader that appends entries to the local log store
        /// or a remote leader that replicates entries to this follower.
        ///
        /// The leader id is used to generate a monotonic increasing IO id, such as [`LogIOId`].
        /// Where [`LogIOId`] is `(leader_id, log_id)`.
        ///
        /// [`LogIOId`]: crate::raft_state::io_state::io_id::IOId
        committed_vote: CommittedVoteOf<C>,

        entries: BatchOf<C, C::Entry>,
    },

    /// Send `committed` to other nodes as `leader_commit`, the log ID they may apply up to.
    ///
    /// The producer decides the value: with relaxed reads it is bounded by the leader's applied
    /// log ID. See `RaftState::follower_apply_bound()`.
    ReplicateCommitted { committed: Option<LogIdOf<C>> },

    /// Broadcast heartbeat to all other nodes.
    BroadcastHeartbeat {
        session_id: ReplicationSessionId<C>,
        bypass_min_interval: bool,
    },

    /// Save the committed log id `upto` to [`RaftLogStorage`].
    ///
    /// Upon startup, the saved committed log ids will be re-applied to the state machine to restore
    /// the latest state.
    ///
    /// Apply log entries from `already_applied`, exclusive up to `upto`, inclusive.
    ///
    /// To `commit` logs, [`RaftLogStorage::save_committed()`] is called. And then committed logs
    /// will be applied to the state machine by calling [`RaftStateMachine::apply()`].
    ///
    /// And if it is a leader, send the applied result to the client that proposed the entry once
    /// Apply is done.
    ///
    ///
    /// [`RaftLogStorage`]: crate::storage::RaftLogStorage
    /// [`RaftLogStorage::save_committed()`]: crate::storage::RaftLogStorage::save_committed
    /// [`RaftStateMachine::apply()`]: crate::storage::RaftStateMachine::apply
    SaveCommittedAndApply {
        already_applied: Option<LogIdOf<C>>,
        upto: LogIdOf<C>,
    },

    /// Replicate log entries to a target.
    Replicate { target: C::NodeId, req: Replicate<C> },

    /// Tell the replication task of `target` that the leader dropped the log plan it runs, and ask
    /// it to confirm, with `inflight_id`, that it no longer reads the log for that plan.
    ///
    /// The task answers with [`Notification::ReplicateCleared`] once the stream session that runs
    /// the plan has ended and no read for the plan is running or can start. Until then the
    /// progress entry of `target` holds back the [`Command::PurgeLog`] of the logs the plan could
    /// read, see [`Inflight::Clear`], so the task never reads a purged log.
    ///
    /// [`Notification::ReplicateCleared`]: crate::core::notification::Notification::ReplicateCleared
    /// [`Inflight::Clear`]: crate::progress::Inflight::Clear
    ClearReplicate { target: C::NodeId, inflight_id: InflightId },

    /// Replicate snapshot to a target.
    ReplicateSnapshot {
        leader_vote: CommittedVoteOf<C>,
        target: C::NodeId,
        inflight_id: InflightId,
    },

    /// Broadcast transfer Leader message to all other nodes.
    BroadcastTransferLeader { req: TransferLeaderRequest<C> },

    /// Close replication streams and heartbeat streams.
    CloseReplicationStreams,

    /// Fail all pending linearizable reads after losing leadership.
    FailPendingReads,

    /// Bring the replication streams and heartbeat workers in line with `targets`, after the
    /// leader's vote or its membership changed.
    ///
    /// The runtime keeps a heartbeat worker for each target, and a replication stream for each
    /// target that receives logs; it closes those of every other target, such as one that left the
    /// membership. The stream and the worker of a target that stays are reused, unless
    /// `close_old_streams` is set or the target has a new stream id, which the engine gives it when
    /// its node metadata changes: then they are closed and new ones start from the target's
    /// progress.
    RebuildReplicationStreams {
        leader_vote: CommittedVoteOf<C>,

        /// Targets to replicate to.
        targets: Vec<TargetProgress<C>>,

        /// Whether to replace the stream and the worker of every target instead of reusing them.
        ///
        /// The engine sets it when a leader is established, and drops the requests in flight of
        /// every target: the streams of an earlier vote must not serve this one. A membership
        /// change leaves it unset, so the streams of targets that stay keep running.
        close_old_streams: bool,
    },

    /// Save vote to storage
    SaveVote { vote: VoteOf<C> },

    /// Send vote requests to the candidate's peers.
    ///
    /// Schedule the candidate's own grant for delivery once RaftCore observes the flush of that
    /// vote's I/O ID.
    SendVote { vote_req: VoteRequest<C> },

    /// Send a Pre-Vote request to all other members.
    ///
    /// Unlike [`SendVote`](Command::SendVote), this does not persist a vote or bump the term; it
    /// only probes whether a quorum would grant a vote at the hypothetical next term.
    SendPreVote { vote_req: VoteRequest<C> },

    /// Purge log from the beginning to `upto`, inclusive.
    ///
    /// Runs once the snapshot covers `upto` and no closed replication task may still read the log
    /// (see [`RaftCore::lingering_replications`]).
    ///
    /// When waiting, a purge with `can_postpone: true` moves to
    /// [`EngineOutput::postponed_commands`] so later commands can proceed; a purge with
    /// `can_postpone: false` stays at the front of the main queue so later log writes wait for it.
    ///
    /// [`RaftCore::lingering_replications`]: crate::core::RaftCore::lingering_replications
    /// [`EngineOutput::postponed_commands`]: crate::engine::EngineOutput::postponed_commands
    PurgeLog {
        upto: LogIdOf<C>,

        /// Whether this purge can move to [`EngineOutput::postponed_commands`] when not yet ready.
        ///
        /// `true` when `upto` is within the stored log: later appends continue from the existing
        /// last log entry, so running them before this purge leaves no hole.
        ///
        /// `false` when `upto` is past the last log (for example, when a follower installs a
        /// snapshot beyond its local log): later appends continue after `upto` and would leave a
        /// hole in [`RaftLogStorage`] if they ran first.
        ///
        /// [`EngineOutput::postponed_commands`]: crate::engine::EngineOutput::postponed_commands
        /// [`RaftLogStorage`]: crate::storage::RaftLogStorage
        can_postpone: bool,
    },

    /// Delete logs that have conflicted with the leader from a follower/learner after log id
    /// `after`, exclusive.
    TruncateLog { after: Option<LogIdOf<C>> },

    /// A command sent to state machine worker [`sm::worker::Worker`].
    ///
    /// The runtime(`RaftCore`) will just forward this command to [`sm::worker::Worker`].
    ///
    /// The worker reports a completion to `RaftCore` with a [`Notification::StateMachine`]: when it
    /// has applied entries, installed a snapshot, or finished or deferred a snapshot build.
    /// `GetSnapshot` answers its caller directly instead, and what an `ExternalFunc` reports is up
    /// to its callback.
    ///
    /// [`Notification::StateMachine`]: crate::core::notification::Notification::StateMachine
    StateMachine { command: sm::Command<C, SM> },

    /// Send result to caller
    Respond {
        when: Option<Condition<C>>,
        resp: Respond<C>,
    },

    /// Enqueue a notification for RaftCore once its condition is met.
    ///
    /// A postponed notification shares the FIFO response queue for its condition type.
    SendNotification {
        when: Option<Condition<C>>,
        notification: Notification<C>,
    },
}

impl<C, SM> Debug for Command<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl<C, SM> fmt::Display for Command<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Command::UpdateIOProgress { when, io_id } => {
                write!(f, "UpdateIOProgress: when: {}, io_id: {}", when.display(), io_id)
            }
            Command::AppendEntries {
                committed_vote: vote,
                entries,
            } => {
                write!(
                    f,
                    "AppendEntries: vote: {}, entries: {}",
                    vote,
                    entries.as_ref().display()
                )
            }
            Command::ReplicateCommitted { committed } => {
                write!(f, "ReplicateCommitted: {}", committed.display())
            }
            Command::BroadcastHeartbeat {
                session_id,
                bypass_min_interval,
            } => {
                write!(
                    f,
                    "BroadcastHeartbeat: session_id:{}, bypass_min_interval:{}",
                    session_id, bypass_min_interval
                )
            }
            Command::SaveCommittedAndApply {
                already_applied: already_committed,
                upto,
            } => write!(f, "SaveCommittedAndApply: ({}, {}]", already_committed.display(), upto),
            Command::Replicate { target, req } => {
                write!(f, "Replicate: target={}, req: {}", target, req)
            }
            Command::ClearReplicate { target, inflight_id } => {
                write!(f, "ClearReplicate: target={}, inflight_id: {}", target, inflight_id)
            }
            Command::ReplicateSnapshot {
                leader_vote,
                target,
                inflight_id,
            } => {
                write!(
                    f,
                    "ReplicateSnapshot: leader_vote: {}, target={}, inflight_id: {}",
                    leader_vote, target, inflight_id
                )
            }
            Command::BroadcastTransferLeader { req } => write!(f, "TransferLeader: {}", req),
            Command::CloseReplicationStreams => write!(f, "CloseReplicationStreams"),
            Command::FailPendingReads => write!(f, "FailPendingReads"),
            Command::RebuildReplicationStreams {
                leader_vote,
                targets,
                close_old_streams,
            } => {
                write!(
                    f,
                    "RebuildReplicationStreams: leader_vote: {}, targets: {}; close_old: {}",
                    leader_vote,
                    targets.display_n(10),
                    close_old_streams
                )
            }
            Command::SaveVote { vote } => write!(f, "SaveVote: {}", vote),
            Command::SendVote { vote_req } => write!(f, "SendVote: {}", vote_req),
            Command::SendPreVote { vote_req } => write!(f, "SendPreVote: {}", vote_req),
            Command::PurgeLog { upto, can_postpone } => {
                write!(f, "PurgeLog: upto: {}, can_postpone: {}", upto, can_postpone)
            }
            Command::TruncateLog { after } => write!(f, "TruncateLog: after: {}", after.display()),
            Command::StateMachine { command } => write!(f, "StateMachine: command: {}", command),
            Command::Respond { when, resp } => write!(f, "Respond: when: {}, resp: {}", when.display(), resp),
            Command::SendNotification { when, notification } => {
                write!(f, "SendNotification: when: {}, {}", when.display(), notification)
            }
        }
    }
}

impl<C, SM> From<sm::Command<C, SM>> for Command<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    fn from(cmd: sm::Command<C, SM>) -> Self {
        Self::StateMachine { command: cmd }
    }
}

/// For unit testing
impl<C, SM> PartialEq for Command<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
    C::Entry: PartialEq,
    BatchOf<C, C::Entry>: PartialEq,
{
    #[rustfmt::skip]
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Command::UpdateIOProgress { when, io_id },        Command::UpdateIOProgress { when: wb, io_id: ab }, )                  => when == wb && io_id == ab,
            (Command::AppendEntries { committed_vote: vote, entries },    Command::AppendEntries { committed_vote: vb, entries: b }, )               => vote == vb && entries == b,
            (Command::ReplicateCommitted { committed },        Command::ReplicateCommitted { committed: b }, )                       =>  committed == b,
            (Command::BroadcastHeartbeat { session_id, bypass_min_interval },       Command::BroadcastHeartbeat { session_id: sb, bypass_min_interval: ib }, ) => session_id == sb && bypass_min_interval == ib,
            (Command::SaveCommittedAndApply { already_applied: already_committed, upto, },      Command::SaveCommittedAndApply { already_applied: b_committed, upto: b_upto, }, )  => already_committed == b_committed && upto == b_upto,
            (Command::Replicate { target, req },               Command::Replicate { target: b_target, req: other_req, }, )           => target == b_target && req == other_req,
            (Command::ClearReplicate { target, inflight_id },  Command::ClearReplicate { target: b, inflight_id: ib })               => target == b && inflight_id == ib,
            (Command::BroadcastTransferLeader { req },         Command::BroadcastTransferLeader { req: b, }, )                       => req == b,
            (Command::RebuildReplicationStreams { leader_vote, targets, close_old_streams },   Command::RebuildReplicationStreams { leader_vote: lb, targets: b, close_old_streams: cb }, ) => leader_vote == lb && targets == b && close_old_streams == cb,
            (Command::SaveVote { vote },                       Command::SaveVote { vote: b })                                        => vote == b,
            (Command::SendVote { vote_req },                   Command::SendVote { vote_req: b }, )                                  => vote_req == b,
            (Command::SendPreVote { vote_req },                Command::SendPreVote { vote_req: b }, )                               => vote_req == b,
            (Command::PurgeLog { upto, can_postpone },         Command::PurgeLog { upto: b, can_postpone: pb })                      => upto == b && can_postpone == pb,
            (Command::TruncateLog { after },                   Command::TruncateLog { after: b }, )                                  => after == b,
            (Command::Respond { when, resp: send },            Command::Respond { when: b_when, resp: b })                           => send == b && when == b_when,
            (Command::StateMachine { command },                Command::StateMachine { command: b })                                 => command == b,
            (Command::CloseReplicationStreams,                 Command::CloseReplicationStreams)                                     => true,
            (Command::FailPendingReads,                        Command::FailPendingReads)                                            => true,
            (Command::ReplicateSnapshot { leader_vote, target, inflight_id }, Command::ReplicateSnapshot { leader_vote: lb, target: tb, inflight_id: ib }) => leader_vote == lb && target == tb && inflight_id == ib,
            (Command::SendNotification { when, notification }, Command::SendNotification { when: b_when, notification: b }) => when == b_when && notification == b,

            // Two different commands are never equal. These arms are spelled out per variant
            // instead of one `_ => false`, so that a newly added variant leaves the match
            // non-exhaustive and fails to compile until it gets a comparison arm above. A
            // catch-all would instead make the new variant silently unequal to itself.
            (Command::UpdateIOProgress { .. },          _) => false,
            (Command::AppendEntries { .. },             _) => false,
            (Command::ReplicateCommitted { .. },        _) => false,
            (Command::BroadcastHeartbeat { .. },        _) => false,
            (Command::SaveCommittedAndApply { .. },     _) => false,
            (Command::Replicate { .. },                 _) => false,
            (Command::ClearReplicate { .. },            _) => false,
            (Command::ReplicateSnapshot { .. },         _) => false,
            (Command::BroadcastTransferLeader { .. },   _) => false,
            (Command::CloseReplicationStreams,          _) => false,
            (Command::FailPendingReads,                 _) => false,
            (Command::RebuildReplicationStreams { .. }, _) => false,
            (Command::SaveVote { .. },                  _) => false,
            (Command::SendVote { .. },                  _) => false,
            (Command::SendPreVote { .. },               _) => false,
            (Command::PurgeLog { .. },                  _) => false,
            (Command::TruncateLog { .. },               _) => false,
            (Command::StateMachine { .. },              _) => false,
            (Command::Respond { .. },                   _) => false,
            (Command::SendNotification { .. },          _) => false,
        }
    }
}

impl<C, SM> Command<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    #[allow(dead_code)]
    #[rustfmt::skip]
    pub(crate) fn name(&self) -> CommandName {
        match self {
            Command::UpdateIOProgress { .. }          => CommandName::UpdateIOProgress,
            Command::AppendEntries { .. }             => CommandName::AppendEntries,
            Command::ReplicateCommitted { .. }        => CommandName::ReplicateCommitted,
            Command::BroadcastHeartbeat { .. }        => CommandName::BroadcastHeartbeat,
            Command::SaveCommittedAndApply { .. }     => CommandName::SaveCommittedAndApply,
            Command::Replicate { .. }                 => CommandName::Replicate,
            Command::ClearReplicate { .. }            => CommandName::ClearReplicate,
            Command::ReplicateSnapshot { .. }         => CommandName::ReplicateSnapshot,
            Command::BroadcastTransferLeader { .. }   => CommandName::BroadcastTransferLeader,
            Command::CloseReplicationStreams          => CommandName::CloseReplicationStreams,
            Command::FailPendingReads                 => CommandName::FailPendingReads,
            Command::RebuildReplicationStreams { .. } => CommandName::RebuildReplicationStreams,
            Command::SaveVote { .. }                  => CommandName::SaveVote,
            Command::SendVote { .. }                  => CommandName::SendVote,
            Command::SendPreVote { .. }               => CommandName::SendPreVote,
            Command::PurgeLog { .. }                  => CommandName::PurgeLog,
            Command::TruncateLog { .. }               => CommandName::TruncateLog,
            Command::StateMachine { command }          => CommandName::StateMachine(command.name()),
            Command::Respond { .. }                   => CommandName::Respond,
            Command::SendNotification { .. }          => CommandName::SendNotification,
        }
    }

    #[allow(dead_code)]
    #[rustfmt::skip]
    pub(crate) fn kind(&self) -> CommandKind {
        match self {
            Command::CloseReplicationStreams          => CommandKind::Main,
            Command::FailPendingReads                 => CommandKind::Main,
            Command::RebuildReplicationStreams { .. } => CommandKind::Main,
            Command::SendNotification { .. }          => CommandKind::Main,
            Command::Respond { .. }                   => CommandKind::Respond,
            // Apply is firstly handled by RaftCore, then forwarded to state machine worker.

            Command::UpdateIOProgress { .. }          => CommandKind::Log,
            Command::AppendEntries { .. }             => CommandKind::Log,
            Command::SaveVote { .. }                  => CommandKind::Log,
            Command::TruncateLog { .. }               => CommandKind::Log,

            Command::PurgeLog { .. }                  => CommandKind::Log,

            Command::ReplicateCommitted { .. }        => CommandKind::Network,
            Command::BroadcastHeartbeat { .. }        => CommandKind::Network,
            Command::Replicate { .. }                 => CommandKind::Network,
            Command::ClearReplicate { .. }            => CommandKind::Network,
            Command::ReplicateSnapshot { .. }         => CommandKind::Network,
            Command::BroadcastTransferLeader { .. }   => CommandKind::Network,
            Command::SendVote { .. }                  => CommandKind::Network,
            Command::SendPreVote { .. }               => CommandKind::Network,

            Command::SaveCommittedAndApply { .. }     => CommandKind::StateMachine,
            Command::StateMachine { .. }              => CommandKind::StateMachine,
        }
    }

    /// Return the condition the command waits for if any.
    #[rustfmt::skip]
    pub(crate) fn condition(&self) -> Option<Condition<C>> {
        match self {
            Command::CloseReplicationStreams          => None,
            Command::FailPendingReads                 => None,
            Command::RebuildReplicationStreams { .. } => None,
            Command::Respond { when, .. }             => when.clone(),

            Command::UpdateIOProgress { when, .. }    => when.clone(),
            Command::AppendEntries { .. }             => None,
            Command::SaveVote { .. }                  => None,
            Command::TruncateLog { .. }               => None,

            Command::PurgeLog { upto, .. }            => Some(Condition::Snapshot { log_id: upto.clone() }),

            Command::ReplicateCommitted { .. }        => None,
            Command::BroadcastHeartbeat { .. }        => None,
            Command::Replicate { .. }                 => None,
            Command::ClearReplicate { .. }            => None,
            Command::ReplicateSnapshot { .. }         => None,
            Command::BroadcastTransferLeader { .. }   => None,
            Command::SendVote { .. }                  => None,
            Command::SendPreVote { .. }               => None,

            Command::SaveCommittedAndApply { .. }     => None,
            Command::StateMachine { command: sm::Command::InstallFullSnapshot { log_io_id, .. } } => {
                // Wait for the installing vote, not the log endpoint that this install advances.
                Some(Condition::IOFlushed { io_id: IOId::new_log_io(log_io_id.committed_vote().clone(), None) })
            }
            Command::StateMachine { .. }              => None,
            Command::SendNotification { when, .. }    => when.clone(),
        }
    }
}

/// A condition to wait for before executing a command or sending a respond.
#[derive(Debug, Clone)]
#[derive(PartialEq, Eq)]
pub(crate) enum Condition<C>
where C: RaftTypeConfig
{
    /// Wait for log IO to be flushed to storage.
    ///
    /// A log IO is uniquely identified by `(leader_id, log_id)`, not just `log_id`,
    /// since the same log index can be written multiple times by different leaders.
    IOFlushed { io_id: IOId<C> },

    /// Wait for log entry to be flushed to storage (without specific leader).
    #[allow(dead_code)]
    LogFlushed { log_id: LogIdOf<C> },

    /// Wait for log entry to be applied to state machine.
    #[allow(dead_code)]
    Applied { log_id: LogIdOf<C> },

    /// Wait for snapshot to be built that includes this log entry.
    Snapshot { log_id: LogIdOf<C> },
}

impl<C> fmt::Display for Condition<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Condition::IOFlushed { io_id } => {
                write!(f, "IOFlushed >= {}", io_id)
            }
            Condition::LogFlushed { log_id } => {
                write!(f, "LogFlushed >= {}", log_id)
            }
            Condition::Applied { log_id } => write!(f, "Applied >= {}", log_id),
            Condition::Snapshot { log_id } => write!(f, "Snapshot >= {}", log_id),
        }
    }
}

impl<C> Condition<C>
where C: RaftTypeConfig
{
    /// Check if the condition is satisfied by the current IO state.
    pub(crate) fn is_met(&self, io_state: &IOState<C>) -> bool {
        match self {
            Condition::IOFlushed { io_id } => self.is_satisfied_by(io_id, io_state.log_progress.flushed()),
            Condition::LogFlushed { log_id } => self.is_satisfied_by(
                log_id,
                io_state.log_progress.flushed().and_then(|io_id| io_id.last_log_id()),
            ),
            Condition::Applied { log_id } => self.is_satisfied_by(log_id, io_state.apply_progress.flushed()),
            Condition::Snapshot { log_id } => self.is_satisfied_by(log_id, io_state.snapshot.flushed()),
        }
    }

    /// Check if actual value satisfies the expected threshold.
    fn is_satisfied_by<T>(&self, expected: &T, actual: Option<&T>) -> bool
    where T: PartialOrd + fmt::Display {
        let Some(actual) = actual else {
            tracing::debug!("{} is not met: actual: None", self);
            return false;
        };

        if actual >= expected {
            tracing::debug!("{} is met: actual: {}", self, actual);
            true
        } else {
            tracing::debug!("{} is not met: actual: {}", self, actual);
            false
        }
    }
}

/// A reply to a caller or a postponed notification for RaftCore.
#[derive(Debug, PartialEq, Eq)]
#[derive(derive_more::From)]
pub(crate) enum Respond<C>
where C: RaftTypeConfig
{
    Vote(ValueSender<C, VoteResponse<C>>),
    AppendEntries(ValueSender<C, AppendResult<C>>),
    InstallFullSnapshot(ValueSender<C, SnapshotResponse<C>>),
    Initialize(ValueSender<C, Result<(), InitializeError<C>>>),
    #[from(skip)]
    Notification(Box<Notification<C>>),
}

impl<C> fmt::Display for Respond<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Respond::Vote(vs) => write!(f, "Vote {}", vs.value()),
            Respond::AppendEntries(vs) => match vs.value() {
                Ok(log_id) => write!(f, "AppendEntries Ok({})", log_id.display()),
                Err(e) => write!(f, "AppendEntries Err({})", e),
            },
            Respond::InstallFullSnapshot(vs) => write!(f, "InstallFullSnapshot {}", vs.value()),
            Respond::Initialize(vs) => write!(f, "Initialize {}", vs.value().as_ref().map(|_x| "()").display()),
            Respond::Notification(notification) => write!(f, "{}", notification),
        }
    }
}

impl<C> Respond<C>
where C: RaftTypeConfig
{
    pub(crate) fn new<T>(res: T, tx: OneshotSenderOf<C, T>) -> Self
    where
        T: Debug + PartialEq + Eq + OptionalSend,
        Self: From<ValueSender<C, T>>,
    {
        Respond::from(ValueSender::new(res, tx))
    }

    /// Send the caller's reply or return a notification for RaftCore to enqueue.
    pub(crate) fn send(self) -> Option<Notification<C>> {
        match self {
            Respond::Vote(x) => x.send(),
            Respond::AppendEntries(x) => x.send(),
            Respond::InstallFullSnapshot(x) => x.send(),
            Respond::Initialize(x) => x.send(),
            Respond::Notification(notification) => return Some(*notification),
        }
        None
    }
}

pub(crate) struct ValueSender<C, T>
where
    T: Debug + PartialEq + Eq + OptionalSend,
    C: RaftTypeConfig,
{
    value: T,
    tx: OneshotSenderOf<C, T>,
}

impl<C, T> Debug for ValueSender<C, T>
where
    T: Debug + PartialEq + Eq + OptionalSend,
    C: RaftTypeConfig,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValueSender").field("value", &self.value).finish()
    }
}

impl<C, T> PartialEq for ValueSender<C, T>
where
    T: Debug + PartialEq + Eq + OptionalSend,
    C: RaftTypeConfig,
{
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<C, T> Eq for ValueSender<C, T>
where
    T: Debug + PartialEq + Eq + OptionalSend,
    C: RaftTypeConfig,
{
}

impl<C, T> ValueSender<C, T>
where
    T: Debug + PartialEq + Eq + OptionalSend,
    C: RaftTypeConfig,
{
    pub(crate) fn new(res: T, tx: OneshotSenderOf<C, T>) -> Self {
        Self { value: res, tx }
    }

    pub(crate) fn value(&self) -> &T {
        &self.value
    }

    pub(crate) fn send(self) {
        self.tx.send(self.value).ok();
    }
}

#[cfg(test)]
mod tests {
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
}
