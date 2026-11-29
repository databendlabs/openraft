#![cfg_attr(feature = "bt", feature(error_generic_member_access))]
#![allow(clippy::uninlined_format_args)]
use tests::fixtures;

mod t10_api_install_snapshot;
mod t10_api_install_snapshot_with_lower_vote;
mod t10_wire_compat_09;
mod t20_startup_snapshot;
mod t30_purge_in_snapshot_logs;
mod t31_snapshot_overrides_membership;
mod t32_snapshot_uses_prev_snap_membership;
mod t33_snapshot_delete_conflict_logs;
mod t34_replication_does_not_block_purge;
mod t35_skipped_snapshot_waits_for_flush;
mod t36_snapshot_truncate_crash;
mod t50_snapshot_line_rate_to_snapshot;
mod t50_snapshot_when_lacking_log;
mod t51_after_snapshot_add_learner_and_request_a_log;
mod t60_snapshot_chunk_size;
mod t61_snapshot_cancel_at_hook;
mod t90_issue_1892_inconsistent_snapshot;
mod t90_issue_2170_snapshot_inside_follower_log;
mod t90_issue_808_snapshot_to_unreachable_node_should_not_block;
