use std::collections::VecDeque;

use crate::RaftTypeConfig;
use crate::config::Config;
use crate::engine::Command;
use crate::engine::Condition;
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

    /// Commands that wait for a condition without holding back the commands behind them.
    ///
    /// [`Self::postpone_command()`] puts a command here only if no later command depends on it
    /// running first: currently a [`Command::PurgeLog`] that stays inside the stored log. The
    /// commands here run in the order they were put here, each once its condition is met, and may
    /// wait indefinitely.
    pub(crate) postponed_commands: VecDeque<Command<C, SM>>,

    /// Pending responds waiting for IO conditions to be met before sending.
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

    /// Put the command to the head of the queue or to a separate pending queue.
    ///
    /// This will be used when the command is not ready to be executed.
    ///
    /// Returns Ok if the cmd is put to a pending queue, means it is not put back, and other
    /// commands in the main queue can still be processed.
    ///
    /// A [`Command::PurgeLog`] inside the stored log goes to the back of
    /// [`Self::postponed_commands`]. A purge past the last log goes back to the front of the main
    /// queue: the log writes behind it continue the log after it.
    pub(crate) fn postpone_command(&mut self, cmd: Command<C, SM>) -> Result<(), &'static str> {
        tracing::debug!("postpone command: {:?}", cmd);

        // For Respond command, put them to separate queue in order not to block other commands.
        // A purge inside the stored log goes to the postponed queue for the same reason.
        // For other commands, put them back to the front of the command queue.
        match cmd {
            Command::Respond { when, resp } => {
                let pending_responds = &mut self.pending_responds;
                match when {
                    None => {
                        unreachable!("Respond command to postpone must have a condition");
                    }
                    Some(Condition::IOFlushed { io_id }) => {
                        pending_responds.on_log_io.push_back(PendingRespond::new(io_id, resp));
                    }
                    Some(Condition::LogFlushed { log_id }) => {
                        pending_responds.on_log_flush.push_back(PendingRespond::new(log_id, resp));
                    }
                    Some(Condition::Applied { log_id }) => {
                        pending_responds.on_apply.push_back(PendingRespond::new(log_id, resp));
                    }
                    Some(Condition::Snapshot { log_id }) => {
                        pending_responds.on_snapshot.push_back(PendingRespond::new(log_id, resp));
                    }
                }
                Ok(())
            }

            Command::PurgeLog {
                past_last_log: false, ..
            } => {
                self.postponed_commands.push_back(cmd);
                Ok(())
            }

            _ => {
                self.commands.push_front(cmd);
                Err("Put back to the front of command queue")
            }
        }
    }

    /// Pop the first command of [`Self::postponed_commands`].
    pub(crate) fn pop_postponed_command(&mut self) -> Option<Command<C, SM>> {
        self.postponed_commands.pop_front()
    }

    /// Put a command back to the front of [`Self::postponed_commands`], as
    /// [`Self::prepend_command()`] does for the main queue.
    pub(crate) fn prepend_postponed_command(&mut self, cmd: Command<C, SM>) {
        self.postponed_commands.push_front(cmd)
    }

    /// Pop the first command to run from the queue.
    pub(crate) fn pop_command(&mut self) -> Option<Command<C, SM>> {
        let cmd = self.commands.pop_front();
        // A drained VecDeque keeps its head where the last pop left it, so each
        // command would write the next slot until the whole allocated buffer is
        // resident. `clear()` on an empty queue moves the head back to slot 0.
        if self.commands.is_empty() {
            self.commands.clear();
        }
        cmd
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
    use crate::batch::Batch;
    use crate::engine::Command;
    use crate::engine::Engine;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::UTLeaderId;
    use crate::engine::testing::log_id;
    use crate::impls::Vote;
    use crate::raft_state::IOState;
    use crate::testing::blank_ent;
    use crate::vote::raft_vote::RaftVoteExt;

    fn append(index: u64) -> Command<UTConfig> {
        Command::AppendEntries {
            committed_vote: Vote::<UTLeaderId>::new(1, 0).to_committed(),
            entries: Batch::of([blank_ent::<UTConfig>(1, 0, index)]),
        }
    }

    fn purge(index: u64, past_last_log: bool) -> Command<UTConfig> {
        Command::PurgeLog {
            upto: log_id(1, 0, index),
            past_last_log,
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
    fn test_waiting_purge_inside_the_log_lets_later_commands_run() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(purge(3, false));
        output.push_command(append(4));

        assert_eq!(Ok(()), pop_and_postpone(&mut output));

        assert_eq!(Some(append(4)), output.pop_command());
        assert_eq!(
            vec![purge(3, false)],
            output.postponed_commands.drain(..).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_waiting_purge_past_the_last_log_holds_later_commands() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(purge(3, true));
        output.push_command(append(4));

        assert!(pop_and_postpone(&mut output).is_err());

        assert_eq!(vec![purge(3, true), append(4)], output.take_commands());
        assert!(output.postponed_commands.is_empty());
    }

    #[test]
    fn test_postponed_purges_keep_their_order() {
        let mut output: EngineOutput<UTConfig> = EngineOutput::default();
        output.push_command(purge(3, false));
        output.push_command(purge(5, false));
        output.push_command(purge(7, true));
        output.push_command(append(8));

        // The two purges inside the log are postponed in order; the purge past the last log stays
        // at the front of the main queue.
        assert_eq!(Ok(()), pop_and_postpone(&mut output));
        assert_eq!(Ok(()), pop_and_postpone(&mut output));
        assert!(pop_and_postpone(&mut output).is_err());

        // A postponed purge that still waits goes back first.
        let first = output.pop_postponed_command().unwrap();
        output.prepend_postponed_command(first);

        let postponed = output.postponed_commands.drain(..).collect::<Vec<_>>();
        assert_eq!(vec![purge(3, false), purge(5, false)], postponed);
        assert_eq!(vec![purge(7, true), append(8)], output.take_commands());
    }

    /// RaftCore keeps purges in the order they were created by running the ready postponed purges
    /// before a purge of the main queue. That needs no further check, because a later purge, which
    /// has a greater `upto`, is never ready while an earlier one waits for its snapshot.
    #[test]
    fn test_later_purge_waits_while_an_earlier_purge_waits() {
        let earlier = purge(3, false).condition().unwrap();
        let later = purge(5, true).condition().unwrap();

        let met = (0..=6)
            .map(|index| {
                // A snapshot covers only applied logs.
                let snapshot = (index > 0).then(|| log_id(1, 0, index));
                let vote = Vote::<UTLeaderId>::new(1, 0);
                let io_state = IOState::<UTConfig>::new("0", &vote, snapshot, snapshot, None);
                (earlier.is_met(&io_state), later.is_met(&io_state))
            })
            .collect::<Vec<_>>();

        let expected = vec![
            (false, false),
            (false, false),
            (false, false),
            (true, false),
            (true, false),
            (true, true),
            (true, true),
        ];
        assert_eq!(expected, met);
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
}
