#![allow(clippy::uninlined_format_args)]
use tests::fixtures;

// The number indicate the preferred running order for these case.
// The later tests may depend on the earlier ones.

mod t10_flush_completion;
mod t10_save_committed;
mod t20_restart_saves_recovered_vote;
mod t21_restart_makes_recovered_log_durable;
