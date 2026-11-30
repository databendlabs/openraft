#![deny(unused_crate_dependencies)]
#![deny(unused_qualifications)]

// Used by bin/bench.rs
use clap as _;
use libc as _;
use maplit as _;

pub mod network;
pub mod store;

pub mod profile;
pub mod profile_request;
pub mod profile_value;
mod wire_append;
mod wire_link;

mod byte_rate;

#[cfg(feature = "apply-pipeline")]
#[openraft::macros::since(version = "0.10.1")]
pub mod apply_pipeline;

#[cfg(feature = "realistic-profiles")]
mod snapshot_data;
