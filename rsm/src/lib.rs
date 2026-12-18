//! Helpers for a replicated state machine built on Openraft.
//!
//! A replicated state machine is the application state that every replica builds by applying the
//! same log entries, so [`RaftStateMachine::apply()`] must give the same result on every replica,
//! and can't read the replica's own clock. The helpers build on the timestamps that the leader
//! stores in each log entry; see [entry timestamps].
//!
//! - [`LogTime`] adds durations to a timestamp, and [`Nanos`] implements it.
//! - [`LogClock`] keeps a state machine's log time: the greatest timestamp it has applied.
//!
//! The default `serde` feature also enables `openraft/serde`.
//!
//! Keep the `serde` feature on whenever any crate in the build enables `openraft/serde`. With
//! `openraft/serde` on, [`RaftTimestamp`] requires serde, and this crate derives serde for its
//! types only under its own `serde` feature. Cargo merges the features of `openraft` across the
//! whole build, so another crate can turn `openraft/serde` on even when this crate is used with
//! `default-features = false`. That build fails to compile.
//!
//! [`RaftStateMachine::apply()`]: openraft::storage::RaftStateMachine::apply
//! [`RaftTimestamp`]: openraft::timestamp::RaftTimestamp
//! [entry timestamps]: openraft::docs::data::entry_timestamp

#![deny(unused_qualifications)]
#![warn(missing_docs)]

mod log_clock;
mod log_time;
mod nanos;

pub use log_clock::LogClock;
pub use log_time::LogTime;
pub use nanos::Nanos;
