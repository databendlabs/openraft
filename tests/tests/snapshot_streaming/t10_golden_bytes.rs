//! Decode the bytes that released Openraft crates wrote for persisted types.
//!
//! `tests/golden/gen` writes them once for each release, into `tests/golden/<version>/`. Each
//! value must decode, from bincode and from JSON, into the value this crate builds, and this crate
//! must encode that value into the same bytes. The one exception is on purpose: 0.10 writes the
//! `snapshot_id` slot of a 0.9 `SnapshotMeta` as an empty string.

use std::fmt::Debug;

use maplit::btreemap;
use maplit::btreeset;
use openraft::BasicNode;
use openraft::Membership;
use openraft::Vote;
use openraft::alias::EntryOf;
use openraft::alias::LeaderIdOf;
use openraft::alias::LogIdOf;
use openraft::alias::MembershipOf;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::StoredMembershipOf;
use openraft::entry::RaftEntry;
use openraft::vote::RaftLeaderIdExt;
use serde::Serialize;
use serde::de::DeserializeOwned;

openraft::declare_raft_types!(GoldenConfig: D = String, R = String);

type C = GoldenConfig;

/// The bincode and the JSON file of `name` in the golden directory of `release`.
macro_rules! golden {
    ($release:literal, $name:literal) => {
        (
            &include_bytes!(concat!("../../golden/", $release, "/", $name, ".bincode"))[..],
            include_str!(concat!("../../golden/", $release, "/", $name, ".json")),
        )
    };
}

/// Whether this crate must encode a value into the bytes of the golden files.
#[derive(Clone, Copy, PartialEq)]
enum Encode {
    Same,
    Changed,
}

/// Checks that the golden `(bincode, json)` both decode into `want`, and, with [`Encode::Same`],
/// that `want` encodes into the same bincode and into JSON with the same fields and values.
fn check<T>((bincode_bytes, json): (&[u8], &str), want: &T, encode: Encode)
where T: Serialize + DeserializeOwned + PartialEq + Debug {
    let from_bincode: T = bincode::deserialize(bincode_bytes).expect("decode the golden bincode");
    assert_eq!(want, &from_bincode, "decoded from bincode");

    let from_json: T = serde_json::from_str(json).expect("decode the golden JSON");
    assert_eq!(want, &from_json, "decoded from JSON");

    if encode == Encode::Same {
        assert_eq!(bincode_bytes, bincode::serialize(want).unwrap(), "encoded as bincode");
        let golden_json: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(golden_json, serde_json::to_value(want).unwrap(), "encoded as JSON");
    }
}

fn log_id(term: u64, node_id: u64, index: u64) -> LogIdOf<C> {
    LogIdOf::<C>::new(LeaderIdOf::<C>::new_committed(term, node_id), index)
}

/// Voters 1, 2 and 3, and learner 4, as the generator builds them.
fn membership() -> MembershipOf<C> {
    let nodes = btreemap! {
        1 => BasicNode::new("n1"),
        2 => BasicNode::new("n2"),
        3 => BasicNode::new("n3"),
        4 => BasicNode::new("n4"),
    };
    Membership::new(vec![btreeset! {1, 2, 3}], nodes).unwrap()
}

fn stored_membership() -> StoredMembershipOf<C> {
    StoredMembershipOf::<C>::new(Some(log_id(1, 1, 1)), membership())
}

fn snapshot_meta() -> SnapshotMetaOf<C> {
    SnapshotMetaOf::<C> {
        last_log_id: Some(log_id(2, 3, 7)),
        last_membership: stored_membership(),
        // The default config has no timestamps, so the layout is that of 0.10.2.
        last_timestamp: Default::default(),
    }
}

#[test]
fn test_decode_what_0_10_2_wrote() {
    check(golden!("v0.10.2", "log_id"), &log_id(2, 3, 5), Encode::Same);
    let vote = Vote::<LeaderIdOf<C>>::new(3, 1);
    check(golden!("v0.10.2", "vote"), &vote, Encode::Same);
    let vote = Vote::<LeaderIdOf<C>>::new_committed(2, 3);
    check(golden!("v0.10.2", "vote_committed"), &vote, Encode::Same);
    let stored = stored_membership();
    check(golden!("v0.10.2", "stored_membership"), &stored, Encode::Same);

    let blank = EntryOf::<C>::new_blank(log_id(2, 3, 5));
    check(golden!("v0.10.2", "entry_blank"), &blank, Encode::Same);
    let normal = EntryOf::<C>::new_normal(log_id(2, 3, 6), "hello".to_string());
    check(golden!("v0.10.2", "entry_normal"), &normal, Encode::Same);
    let entry = EntryOf::<C>::new_membership(log_id(2, 3, 7), membership());
    check(golden!("v0.10.2", "entry_membership"), &entry, Encode::Same);

    check(golden!("v0.10.2", "snapshot_meta"), &snapshot_meta(), Encode::Same);
}

#[test]
fn test_decode_what_0_9_26_wrote() {
    check(golden!("v0.9.26", "log_id"), &log_id(2, 3, 5), Encode::Same);
    let vote = Vote::<LeaderIdOf<C>>::new(3, 1);
    check(golden!("v0.9.26", "vote"), &vote, Encode::Same);
    let vote = Vote::<LeaderIdOf<C>>::new_committed(2, 3);
    check(golden!("v0.9.26", "vote_committed"), &vote, Encode::Same);
    let stored = stored_membership();
    check(golden!("v0.9.26", "stored_membership"), &stored, Encode::Same);

    let blank = EntryOf::<C>::new_blank(log_id(2, 3, 5));
    check(golden!("v0.9.26", "entry_blank"), &blank, Encode::Same);
    let normal = EntryOf::<C>::new_normal(log_id(2, 3, 6), "hello".to_string());
    check(golden!("v0.9.26", "entry_normal"), &normal, Encode::Same);
    let entry = EntryOf::<C>::new_membership(log_id(2, 3, 7), membership());
    check(golden!("v0.9.26", "entry_membership"), &entry, Encode::Same);

    // 0.9 wrote "snap-1" as the `snapshot_id`; this crate ignores it, and writes an empty one.
    check(golden!("v0.9.26", "snapshot_meta"), &snapshot_meta(), Encode::Changed);
}
