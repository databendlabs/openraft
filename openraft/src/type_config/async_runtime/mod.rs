//! `async` runtime interface.
//!
//! `async` runtime is an abstraction over different asynchronous runtimes, such as `tokio`,
//! `async-std`, etc.
//!
//! This module re-exports a selection of the traits and types of the `openraft-rt` crate. The
//! complete runtime interface, which a runtime implementation needs, is the whole crate,
//! available as [`openraft::rt`](crate::rt).

// Re-export a selection of the public items of openraft-rt.
pub use openraft_rt::AsyncRuntime;
pub use openraft_rt::CancelHandle;
pub use openraft_rt::Instant;
pub use openraft_rt::Mpsc;
pub use openraft_rt::MpscReceiver;
pub use openraft_rt::MpscSender;
pub use openraft_rt::MpscWeakSender;
pub use openraft_rt::Mutex;
pub use openraft_rt::Oneshot;
pub use openraft_rt::OneshotSender;
pub use openraft_rt::RecvError;
pub use openraft_rt::Select2;
pub use openraft_rt::Select3;
pub use openraft_rt::Select4;
pub use openraft_rt::Select5;
pub use openraft_rt::SendError;
pub use openraft_rt::TryRecvError;
pub use openraft_rt::Watch;
pub use openraft_rt::WatchReceiver;
pub use openraft_rt::WatchSender;
pub use openraft_rt::instant;
pub use openraft_rt::mpsc;
pub use openraft_rt::mutex;
pub use openraft_rt::oneshot;
pub use openraft_rt::watch;
#[cfg(feature = "tokio-rt")]
#[deprecated(since = "0.10.0", note = "use `openraft_rt_tokio::TokioInstant` directly")]
pub use openraft_rt_tokio::TokioInstant;

#[cfg(test)]
pub(crate) mod hook_mpsc;
#[cfg(test)]
pub(crate) mod hook_runtime;
#[cfg(test)]
pub(crate) mod hook_watch;
