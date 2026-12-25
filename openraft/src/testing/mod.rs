//! Conformance suites and test helpers for Openraft implementations.
//!
//! ## Modules
//!
//! - [`common`]: helpers that build log IDs and log entries for tests.
//! - [`log`]: storage suites. [`log::Suite`] checks a [`RaftLogStorage`] and [`RaftStateMachine`]
//!   pair against the storage contracts. [`log::ApplicationSuite`] checks that a state machine
//!   returns the same responses and reaches the same state however `apply()` groups the entries.
//! - [`runtime`]: [`runtime::Suite`] checks an [`AsyncRuntime`] implementation.
//!
//! ## Testing a storage implementation
//!
//! Implement [`StoreBuilder`] to create the log store and state machine under test. The suite
//! calls it once for each case, so each call must return a fresh, empty pair.
//! [`Suite::test_all()`] is async. It panics when a check fails, and returns the first error that
//! the builder or the stores return. Run it to completion on the runtime of the type config, and
//! unwrap the result so that an error also fails the test:
//!
//! ```no_run
//! # #![deny(unused_must_use)] // Fail if the test drops the suite's future or its result.
//! use openraft::StorageError;
//! use openraft::testing::log::StoreBuilder;
//! use openraft::testing::log::Suite;
//! use openraft::type_config::TypeConfigExt;
//! # use std::fmt::Debug;
//! # use std::io;
//! # use std::ops::RangeBounds;
//! #
//! # use futures_util::Stream;
//! # use openraft::OptionalSend;
//! # use openraft::RaftLogReader;
//! # use openraft::RaftSnapshotBuilder;
//! # use openraft::storage::AppliedState;
//! # use openraft::storage::EntryResponder;
//! # use openraft::storage::IOFlushed;
//! # use openraft::storage::LogState;
//! # use openraft::storage::RaftLogStorage;
//! # use openraft::storage::RaftStateMachine;
//! # use openraft::type_config::alias::EntryOf;
//! # use openraft::type_config::alias::LogIdOf;
//! # use openraft::type_config::alias::SnapshotMetaOf;
//! # use openraft::type_config::alias::SnapshotOf;
//! # use openraft::type_config::alias::VoteOf;
//! #
//! # openraft::declare_raft_types!(pub TypeConfig);
//! #
//! # #[derive(Default)]
//! # pub struct MyLogStore;
//! #
//! # impl RaftLogReader<TypeConfig> for MyLogStore {
//! #     async fn try_get_log_entries<RB>(&mut self, _range: RB) -> Result<Vec<EntryOf<TypeConfig>>, io::Error>
//! #     where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn read_vote(&mut self) -> Result<Option<VoteOf<TypeConfig>>, io::Error> {
//! #         unimplemented!()
//! #     }
//! # }
//! #
//! # impl RaftLogStorage<TypeConfig> for MyLogStore {
//! #     type LogReader = Self;
//! #
//! #     async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn get_log_reader(&mut self) -> Self::LogReader {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn save_vote(&mut self, _vote: &VoteOf<TypeConfig>) -> Result<(), io::Error> {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn append<I>(&mut self, _entries: I, _callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
//! #     where
//! #         I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend,
//! #         I::IntoIter: OptionalSend,
//! #     {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn truncate_after(&mut self, _last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn purge(&mut self, _log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
//! #         unimplemented!()
//! #     }
//! # }
//! #
//! # #[derive(Default)]
//! # pub struct MyStateMachine;
//! #
//! # impl RaftStateMachine<TypeConfig> for MyStateMachine {
//! #     type SnapshotData = ();
//! #     type SnapshotBuilder = Self;
//! #
//! #     async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn apply<Strm>(&mut self, _entries: Strm) -> Result<(), io::Error>
//! #     where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn install_snapshot(&mut self, _meta: &SnapshotMetaOf<TypeConfig>, _snapshot: ()) -> Result<(), io::Error> {
//! #         unimplemented!()
//! #     }
//! #
//! #     async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<TypeConfig, ()>>, io::Error> {
//! #         unimplemented!()
//! #     }
//! # }
//! #
//! # impl RaftSnapshotBuilder<TypeConfig> for MyStateMachine {
//! #     type SnapshotData = ();
//! #
//! #     async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, ()>, io::Error> {
//! #         unimplemented!()
//! #     }
//! # }
//!
//! struct MyStoreBuilder;
//!
//! impl StoreBuilder<TypeConfig, MyLogStore, MyStateMachine> for MyStoreBuilder {
//!     async fn build(&self) -> Result<((), MyLogStore, MyStateMachine), StorageError<TypeConfig>> {
//!         Ok(((), MyLogStore::default(), MyStateMachine::default()))
//!     }
//! }
//!
//! # // Rustdoc builds this example outside test mode, which drops a `#[test]` function without
//! # // compiling it. The macro removes the attribute, so the test below is type-checked.
//! # macro_rules! without_test_attr {
//! #     (#[test] $test:item) => {
//! #         $test
//! #     };
//! # }
//! # without_test_attr! {
//! #[test]
//! fn test_my_storage() {
//!     TypeConfig::run(async {
//!         Suite::test_all(MyStoreBuilder).await.unwrap();
//!     });
//! }
//! # }
//! #
//! # fn main() {
//! #     test_my_storage();
//! # }
//! ```
//!
//! The first type parameters of [`StoreBuilder`] are the type config, the log store, and the
//! state machine. The last one, the guard type `G`, defaults to `()`. A store backed by files
//! returns a guard that keeps them until the case ends, such as the temporary directory in the
//! template of the [getting started guide][guide].
//!
//! With the [`proptest`][proptest-feature] feature, [`Suite::test_all()`] also runs a model test
//! of the log store: random sequences of the log store calls that Openraft makes, each on a fresh
//! store from the builder, checked after each call against a model of the store. Enable the
//! feature in the dev-dependencies of the storage crate.
//!
//! [`RaftLogStorage`]: crate::storage::RaftLogStorage
//! [`RaftStateMachine`]: crate::storage::RaftStateMachine
//! [`AsyncRuntime`]: crate::AsyncRuntime
//! [`StoreBuilder`]: log::StoreBuilder
//! [`Suite::test_all()`]: log::Suite::test_all
//! [guide]: crate::docs::getting_started#ensure-the-storage-implementation-is-correct
//! [proptest-feature]: crate::docs::feature_flags#feature-flag-proptest

pub mod common;
pub mod log;
#[cfg(feature = "serde")]
#[openraft_macros::since(version = "0.10.3")]
pub mod unstamped_snapshot_fields;

pub use common::*;

/// Runtime test utilities re-exported from `openraft_rt::testing`.
pub mod runtime {
    pub use openraft_rt::testing::Suite;
}
