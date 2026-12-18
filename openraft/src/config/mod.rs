//! Raft configuration and runtime settings.
//!
//! This module defines configuration types for controlling Raft behavior.
//!
//! ## Key Types
//!
//! - [`Config`] - Main configuration for Raft runtime behavior
//! - [`SnapshotPolicy`] - Policy for triggering automatic snapshots
//! - [`StepDownPolicy`] - Policy for stepping down a removed Leader
//! - [`RuntimeConfig`] - Dynamic configuration that can be changed at runtime
//! - [`ConfigError`] - Configuration validation errors
//! - [`InvalidValueReason`] - Why a configuration field value failed validation
//!
//! ## Overview
//!
//! [`Config`] controls key aspects of Raft operation:
//! - **Election timeouts**: Min/max duration before starting election
//! - **Heartbeat interval**: Frequency of leader heartbeats to followers
//! - **Replication settings**: Max entries per payload, lag thresholds
//! - **Snapshot policy**: When to trigger automatic snapshots
//! - **Log management**: Purge batch size, max logs to keep
//!
//! ## Usage
//!
//! ```ignore
//! use openraft::Config;
//!
//! let config = Config {
//!     heartbeat_interval: 50,
//!     election_timeout_min: 150,
//!     election_timeout_max: 300,
//!     ..Default::default()
//! };
//!
//! let config = config.validate()?;
//! ```
//!
//! See [`Config`] for all available options and their defaults.

#[allow(clippy::module_inception)]
mod config;
#[cfg(any(feature = "clap", feature = "serde", test))]
mod duration;
mod error;
mod invalid_value_reason;
#[cfg(feature = "clap")]
mod parser;
mod runtime_config;
mod step_down_policy;

#[cfg(test)]
mod config_prop_test;
#[cfg(test)]
mod config_test;

#[cfg(all(test, feature = "clap"))]
mod config_clap_test;

pub use config::Config;
pub use config::SnapshotPolicy;
pub use error::ConfigError;
pub use invalid_value_reason::InvalidValueReason;
pub(crate) use runtime_config::RuntimeConfig;
pub use step_down_policy::StepDownPolicy;
