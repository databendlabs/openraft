//! The Raft type config of the cluster benchmark, on `CompioRuntime`.

use std::io::Cursor;

use openraft::alias::EntryOf;
use openraft::alias::EntryPayloadOf;
use openraft::alias::LogIdOf;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::alias::StoredMembershipOf;
use openraft::alias::VoteOf;
use openraft_rt_compio::CompioRuntime;

openraft::declare_raft_types!(
    /// Writes carry a `u64`, and the state machine answers with the value it applied.
    pub TypeConfig:
        D = u64,
        R = u64,
        AsyncRuntime = CompioRuntime,
);

pub type SnapshotData = Cursor<Vec<u8>>;
pub type LogId = LogIdOf<TypeConfig>;
pub type Vote = VoteOf<TypeConfig>;
pub type Entry = EntryOf<TypeConfig>;
pub type EntryPayload = EntryPayloadOf<TypeConfig>;
pub type StoredMembership = StoredMembershipOf<TypeConfig>;
pub type SnapshotMeta = SnapshotMetaOf<TypeConfig>;
pub type Snapshot = SnapshotOf<TypeConfig, SnapshotData>;
pub type Raft = openraft::Raft<TypeConfig, std::rc::Rc<crate::state_machine::StateMachine>>;
