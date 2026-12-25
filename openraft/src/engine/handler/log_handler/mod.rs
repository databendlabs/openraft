use display_more::DisplayOptionExt;

use crate::LogIdOptionExt;
use crate::RaftState;
use crate::RaftTypeConfig;
use crate::engine::Command;
use crate::engine::EngineConfig;
use crate::engine::EngineOutput;
use crate::log_id::ref_log_id::RefLogId;
use crate::raft_state::LogStateReader;
use crate::storage::RaftStateMachine;
use crate::type_config::alias::LogIdOf;

#[cfg(test)]
mod calc_purge_upto_test;
#[cfg(test)]
mod purge_log_test;

/// Handle raft-log related operations
pub(crate) struct LogHandler<'x, C, SM = ()>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    pub(crate) config: &'x mut EngineConfig<C>,
    pub(crate) state: &'x mut RaftState<C>,
    pub(crate) output: &'x mut EngineOutput<C, SM>,
}

impl<'x, C, SM> LogHandler<'x, C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    pub(crate) fn new(
        config: &'x mut EngineConfig<C>,
        state: &'x mut RaftState<C>,
        output: &'x mut EngineOutput<C, SM>,
    ) -> Self {
        Self { config, state, output }
    }

    /// Purge log entries up to `RaftState.purge_upto()`, inclusive.
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) fn purge_log(&mut self) {
        let st = &mut self.state;
        let purge_upto = st.purge_upto();

        tracing::info!(
            "purge log, last_purged: {}, purge_upto: {}",
            st.last_purged_log_id().display(),
            purge_upto.display()
        );

        if purge_upto <= st.last_purged_log_id() {
            return;
        }

        let upto = purge_upto.unwrap().clone();

        // Decide before `accept_purge()`, which advances `last_log_id` to `upto` when purging
        // past the last log. A purge within the stored log can be postponed without leaving a
        // hole in the log store if later appends run first.
        let can_postpone = upto.index() < st.last_log_id().next_index();

        st.accept_purge(&upto);
        self.output.push_command(Command::PurgeLog { upto, can_postpone });
    }

    /// Update the next log id to purge up to, if more logs can be purged, according to the
    /// configured policy.
    ///
    /// This method is called after building a snapshot because openraft only purges logs that are
    /// already included in the snapshot.
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) fn schedule_policy_based_purge(&mut self) {
        // A purge that `trigger_purge_log()` scheduled may already reach beyond this point while it
        // waits for replication to release the logs; never move it back.
        if let Some(purge_upto) = self.calc_purge_upto()
            && self.state.purge_upto() < Some(&purge_upto)
        {
            self.update_purge_upto(purge_upto);
        }
    }

    /// Update the log id it expects to purge up to. It won't trigger the purge immediately.
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) fn update_purge_upto(&mut self, purge_upto: LogIdOf<C>) {
        debug_assert!(self.state.purge_upto() <= Some(&purge_upto));
        self.state.purge_upto = Some(purge_upto);
    }

    /// Calculate the log id up to which to purge, inclusive.
    ///
    /// Only logs included in the snapshot will be purged.
    /// It may return None if there is no log to purge.
    ///
    /// `max_keep` specifies the number of applied logs to keep.
    /// `max_keep==0` means every applied log can be purged.
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) fn calc_purge_upto(&self) -> Option<LogIdOf<C>> {
        let st = &self.state;
        let max_keep = self.config.max_in_snapshot_log_to_keep;
        let batch_size = self.config.purge_batch_size;

        // The logs at `[purge_start, purge_end)` may be purged: those before are purged already,
        // and the last `max_keep` logs in the snapshot are kept.
        let purge_start = st.last_purged_log_id().next_index();
        let purge_end = self.state.snapshot_meta.last_log_id().next_index().saturating_sub(max_keep);
        let eligible = purge_end.saturating_sub(purge_start);

        tracing::debug!(
            "calculate purge range: up to index {}, snapshot_last_log_id: {:?}, max_keep: {}",
            purge_end,
            self.state.snapshot_meta.last_log_id(),
            max_keep
        );

        if eligible == 0 || eligible < batch_size {
            tracing::debug!(
                "skip purge: batch not full, snapshot_last_log_id: {:?}, max_keep: {}, last_purged: {}, batch_size: {}, purge_end: {}",
                self.state.snapshot_meta.last_log_id(),
                max_keep,
                st.last_purged_log_id().display(),
                batch_size,
                purge_end
            );
            return None;
        }

        // `eligible > 0`, so `purge_end > 0`.
        let log_id = self.state.log_ids.ref_at(purge_end - 1);
        debug_assert!(
            log_id.is_some(),
            "log id not found at {}, engine.state:{:?}",
            purge_end - 1,
            st
        );

        log_id.map(RefLogId::into_log_id)
    }
}
