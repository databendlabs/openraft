#![deny(unused_crate_dependencies)]
#![deny(unused_qualifications)]

// Used by bin/bench.rs. The optional dependencies of the `tokio-console` and `flamegraph` features
// are gated on their own features, which are on exactly when Cargo links the crates.
use clap as _;
#[cfg(feature = "console-subscriber")]
use console_subscriber as _;
use libc as _;
#[cfg(feature = "tracing-flame")]
use tracing_flame as _;
#[cfg(feature = "tracing-subscriber")]
use tracing_subscriber as _;

pub mod network;
pub mod store;

pub mod profile;
pub mod profile_request;
pub mod profile_value;
mod wire_append;
mod wire_link;

mod byte_rate;
mod delays;

#[cfg(feature = "apply-pipeline")]
#[openraft::macros::since(version = "0.10.1")]
pub mod apply_pipeline;

#[cfg(feature = "realistic-profiles")]
mod snapshot_data;
