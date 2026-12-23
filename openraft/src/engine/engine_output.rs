use std::collections::VecDeque;

use crate::RaftTypeConfig;
use crate::config::Config;
use crate::engine::Command;
use crate::engine::Condition;
use crate::engine::Respond;
use crate::engine::command_scheduler::CommandScheduler;
use crate::engine::pending_responds::PendingResponds;
use crate::engine::respond_command::PendingRespond;
use crate::storage::RaftStateMachine;

/// The entry of output from Engine to the runtime.
#[derive(Debug)]
pub(crate) struct EngineOutput<C, SM = ()>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    /// Command queue that needs to be executed by `RaftRuntime`.
    pub(crate) commands: VecDeque<Command<C, SM>>,

    /// Commands waiting for their conditions without blocking [`Self::commands`].
    ///
    /// Executed in FIFO order when ready, stopping at the first command whose condition is not
    /// met. [`Self::postpone_command()`] places a command here only when later commands do not
    /// depend on it running first (currently [`Command::PurgeLog`] with `can_postpone: true`).
    pub(crate) postponed_commands: VecDeque<Command<C, SM>>,

    /// Replies and notifications waiting for IO conditions to be met before sending.
    pub(crate) pending_responds: PendingResponds<C>,
}

impl<C, SM> Default for EngineOutput<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    /// Many Raft groups in one process each hold these queues, so every queue starts without a
    /// buffer. A queue keeps the capacity it grows to.
    fn default() -> Self {
        Self {
            commands: VecDeque::new(),
            postponed_commands: VecDeque::new(),
            pending_responds: PendingResponds::default(),
        }
    }
}

impl<C, SM> EngineOutput<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    pub(crate) fn len(&self) -> usize {
        self.commands.len()
    }

    /// Push a command to the queue.
    pub(crate) fn push_command(&mut self, cmd: Command<C, SM>) {
        tracing::debug!("push command: {:?}", cmd);
        self.commands.push_back(cmd)
    }

    pub(crate) fn prepend_command(&mut self, cmd: Command<C, SM>) {
        tracing::debug!("push front command: {:?}", cmd);
        self.commands.push_front(cmd)
    }

    /// Put a command that is not yet ready either into a side queue or back at the front of
    /// [`Self::commands`].
    ///
    /// Returns `Ok(())` if `cmd` was moved to a side queue, allowing the caller to keep
    /// running later commands. Returns `Err` if `cmd` was put back at the front of
    /// [`Self::commands`] and must run before later commands.
    pub(crate) fn postpone_command(&mut self, cmd: Command<C, SM>) -> Result<(), &'static str> {
        tracing::debug!("postpone command: {:?}", cmd);

        let (when, respond) = match cmd {
            Command::Respond { when, resp } => (when, resp),

            Command::PurgeLog { can_postpone: true, .. } => {
                self.postponed_commands.push_back(cmd);
                return Ok(());
            }

            Command::SendNotification { when, notification } => {
                let respond = Respond::Notification(Box::new(notification));
                (when, respond)
            }

            _ => {
                self.commands.push_front(cmd);
                return Err("Put back to the front of command queue");
            }
        };

        let when = when.expect("postponed reply or notification must have a condition");
        let pending_responds = &mut self.pending_responds;
        match when {
            Condition::IOFlushed { io_id } => {
                pending_responds.on_log_io.push_back(PendingRespond::new(io_id, respond));
            }
            Condition::LogFlushed { log_id } => {
                pending_responds.on_log_flush.push_back(PendingRespond::new(log_id, respond));
            }
            Condition::Applied { log_id } => {
                pending_responds.on_apply.push_back(PendingRespond::new(log_id, respond));
            }
            Condition::Snapshot { log_id } => {
                pending_responds.on_snapshot.push_back(PendingRespond::new(log_id, respond));
            }
        }
        Ok(())
    }

    /// Pop the first command from `queue`, resetting its head to slot 0 once empty.
    ///
    /// A drained `VecDeque` keeps its head where the last pop left it, so each command would write
    /// the next slot until the whole allocated buffer is resident. `clear()` on an empty queue
    /// moves the head back to slot 0.
    fn pop_front_reset<T>(queue: &mut VecDeque<T>) -> Option<T> {
        let item = queue.pop_front();
        if queue.is_empty() {
            queue.clear();
        }
        item
    }

    /// Pop the first command from [`Self::postponed_commands`].
    pub(crate) fn pop_postponed_command(&mut self) -> Option<Command<C, SM>> {
        Self::pop_front_reset(&mut self.postponed_commands)
    }

    /// Put a command back at the front of [`Self::postponed_commands`].
    pub(crate) fn prepend_postponed_command(&mut self, cmd: Command<C, SM>) {
        tracing::debug!("push front postponed command: {:?}", cmd);
        self.postponed_commands.push_front(cmd);
    }

    /// Pop the first command to run from the main queue.
    pub(crate) fn pop_command(&mut self) -> Option<Command<C, SM>> {
        Self::pop_front_reset(&mut self.commands)
    }

    /// Iterate all queued commands.
    pub(crate) fn iter_commands(&self) -> impl Iterator<Item = &Command<C, SM>> {
        self.commands.iter()
    }

    /// Take all queued commands and clear the queue.
    #[cfg(test)]
    pub(crate) fn take_commands(&mut self) -> Vec<Command<C, SM>> {
        self.commands.drain(..).collect()
    }

    /// Clear all queued commands.
    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn clear_commands(&mut self) {
        self.commands.clear()
    }

    /// Reorganize commands for better I/O performance.
    ///
    /// Currently performs:
    /// - Merging consecutive `AppendEntries` commands at the front of the queue, with the same
    ///   committed vote, into one
    ///
    /// [`Config::max_append_entries()`] limits the merge, to avoid high latency from writing very
    /// large batches to storage: a command is merged only if the combined entry count stays at or
    /// below it. So 0 merges no two commands that hold entries. The first command is kept whole,
    /// even when it already holds more entries than the limit.
    pub(crate) fn sched_commands(&mut self, config: &Config) {
        let mut scheduler = CommandScheduler::new(config, self);
        scheduler.merge_front_append_entries();
    }
}

#[cfg(test)]
mod tests {
    use super::EngineOutput;
    use crate::Config;
    use crate::batch::Batch;
    use crate::core::notification::Notification;
    use crate::engine::Command;
    use crate::engine::Condition;
    use crate::engine::Engine;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::UTLeaderId;
    use crate::engine::testing::log_id;
    use crate::impls::Vote;
    use crate::testing::blank_ent;
    use crate::vote::raft_vote::RaftVoteExt;

    fn append(index: u64) -> Command<UTConfig> {
        Command::AppendEntries {
            committed_vote: Vote::<UTLeaderId>::new(1, 0).to_committed(),
            entries: Batch::of([blank_ent::<UTConfig>(1, 0, index)]),
        }
    }

    fn purge(index: u64, can_postpone: bool) -> Command<UTConfig> {
        Command::PurgeLog {
            upto: log_id(1, 0, index),
            can_postpone,
        }
    }

    /// Pop the first command of the main queue and postpone it, as RaftCore does with a command
    /// that cannot run yet.
    fn pop_and_postpone(output: &mut EngineOutput<UTConfig>) -> Result<(), &'static str> {
        let cmd = output.pop_command().unwrap();
        output.postpone_command(cmd)
    }

    #[test]
    fn test_new_engine_holds_no_queue_buffers() {
        let engine = Engine::<UTConfig>::testing_default(0);
        let output = &engine.output;
        let pending = &output.pending_responds;

        let capacities = [
            output.commands.capacity(),
            output.postponed_commands.capacity(),
            pending.on_log_io.capacity(),
            pending.on_log_flush.capacity(),
            pending.on_apply.capacity(),
            pending.on_snapshot.capacity(),
        ];
        assert_eq!([0; 6], capacities);
    }

    #[test]
    fn test_postpone_command_moves_postponable_purge_to_postponed_queue() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(purge(3, true));
        output.push_command(append(4));

        assert_eq!(Ok(()), pop_and_postpone(&mut output));

        assert_eq!(Some(append(4)), output.pop_command());
        assert_eq!(
            vec![purge(3, true)],
            output.postponed_commands.drain(..).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_postpone_command_keeps_blocking_purge_at_front() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(purge(3, false));
        output.push_command(append(4));

        assert!(pop_and_postpone(&mut output).is_err());

        assert_eq!(vec![purge(3, false), append(4)], output.take_commands());
        assert!(output.postponed_commands.is_empty());
    }

    #[test]
    fn test_postponed_purges_keep_fifo_order() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(purge(3, true));
        output.push_command(purge(5, true));
        output.push_command(purge(7, false));
        output.push_command(append(8));

        // Postponable purges move to `postponed_commands` in FIFO order; a non-postponable purge
        // stays at the front of the main queue.
        assert_eq!(Ok(()), pop_and_postpone(&mut output));
        assert_eq!(Ok(()), pop_and_postpone(&mut output));
        assert!(pop_and_postpone(&mut output).is_err());

        // A postponed purge that is still not ready goes back to the front.
        let first = output.pop_postponed_command().unwrap();
        output.prepend_postponed_command(first);

        let postponed = output.postponed_commands.drain(..).collect::<Vec<_>>();
        assert_eq!(vec![purge(3, true), purge(5, true)], postponed);
        assert_eq!(vec![purge(7, false), append(8)], output.take_commands());
    }

    #[test]
    fn test_pop_postponed_command_reuses_slot_zero_once_empty() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        assert_eq!(Ok(()), output.postpone_command(purge(3, true)));
        let first_slot = output.postponed_commands.as_slices().0.as_ptr();

        assert_eq!(Some(purge(3, true)), output.pop_postponed_command());
        assert_eq!(Ok(()), output.postpone_command(purge(5, true)));
        assert_eq!(output.postponed_commands.as_slices().0.as_ptr(), first_slot);
    }

    #[test]
    fn test_pop_command_reuses_slot_zero_once_empty() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(append(1));
        let first_slot = output.commands.as_slices().0.as_ptr();

        assert!(output.pop_command().is_some());
        output.push_command(append(2));
        assert_eq!(output.commands.as_slices().0.as_ptr(), first_slot);
    }

    #[test]
    fn test_commands_grow_and_retain_capacity() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        assert_eq!(0, output.commands.capacity());

        output.push_command(append(1));
        output.push_command(append(2));
        let capacity = output.commands.capacity();
        let grew = capacity > 1;
        assert!(grew);

        let mut commands = Vec::new();
        while let Some(command) = output.pop_command() {
            commands.push(command);
        }
        let expected = vec![append(1), append(2)];
        assert_eq!(expected, commands);
        let retained_capacity = output.commands.capacity();
        assert_eq!(capacity, retained_capacity);
    }

    /// A postponed notification waits for its condition with the replies, out of the main queue.
    #[test]
    fn test_postpone_command_queues_notification_by_its_condition() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        let cmd = Command::SendNotification {
            when: Some(Condition::Snapshot {
                log_id: log_id(1, 0, 5),
            }),
            notification: Notification::LogPurged { upto: log_id(1, 0, 3) },
        };

        assert_eq!(Ok(()), output.postpone_command(cmd));

        assert_eq!(0, output.len());
        assert_eq!(1, output.pending_responds.on_snapshot.len());
    }

    /// `len()` and `iter_commands()` see the queued commands in order.
    #[test]
    fn test_len_and_iter_commands() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(append(1));
        output.push_command(purge(1, true));

        assert_eq!(2, output.len());
        assert_eq!(
            vec![&append(1), &purge(1, true)],
            output.iter_commands().collect::<Vec<_>>()
        );
    }

    /// `sched_commands()` merges the `AppendEntries` at the front of the queue.
    #[test]
    fn test_sched_commands_merges_front_append_entries() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(append(1));
        output.push_command(append(2));

        output.sched_commands(&Config::default());

        let merged = Command::AppendEntries {
            committed_vote: Vote::<UTLeaderId>::new(1, 0).to_committed(),
            entries: Batch::of([1, 2].map(|i| blank_ent::<UTConfig>(1, 0, i))),
        };
        assert_eq!(vec![merged], output.take_commands());
    }
}
