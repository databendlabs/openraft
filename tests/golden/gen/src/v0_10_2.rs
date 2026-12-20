//! The values, built with Openraft 0.10.2.

use std::path::Path;

use maplit::btreemap;
use maplit::btreeset;
use openraft_v0_10_2::BasicNode;
use openraft_v0_10_2::Membership;
use openraft_v0_10_2::Vote;
use openraft_v0_10_2::alias::EntryOf;
use openraft_v0_10_2::alias::LeaderIdOf;
use openraft_v0_10_2::alias::LogIdOf;
use openraft_v0_10_2::alias::MembershipOf;
use openraft_v0_10_2::alias::SnapshotMetaOf;
use openraft_v0_10_2::alias::StoredMembershipOf;
use openraft_v0_10_2::entry::RaftEntry;
use openraft_v0_10_2::vote::RaftLeaderIdExt;

use crate::write;

openraft_v0_10_2::declare_raft_types!(pub GoldenConfig: D = String, R = String);

type C = GoldenConfig;

fn log_id(term: u64, node_id: u64, index: u64) -> LogIdOf<C> {
    LogIdOf::<C>::new(LeaderIdOf::<C>::new_committed(term, node_id), index)
}

/// Voters 1, 2 and 3, and learner 4.
fn membership() -> MembershipOf<C> {
    let nodes = btreemap! {
        1 => BasicNode::new("n1"),
        2 => BasicNode::new("n2"),
        3 => BasicNode::new("n3"),
        4 => BasicNode::new("n4"),
    };
    Membership::new(vec![btreeset! {1, 2, 3}], nodes).expect("every voter has a node")
}

fn stored_membership() -> StoredMembershipOf<C> {
    StoredMembershipOf::<C>::new(Some(log_id(1, 1, 1)), membership())
}

pub fn write_all(dir: &Path) {
    write(dir, "log_id", &log_id(2, 3, 5));
    write(dir, "vote", &Vote::<LeaderIdOf<C>>::new(3, 1));
    write(dir, "vote_committed", &Vote::<LeaderIdOf<C>>::new_committed(2, 3));
    write(dir, "stored_membership", &stored_membership());
    write(dir, "entry_blank", &EntryOf::<C>::new_blank(log_id(2, 3, 5)));
    write(
        dir,
        "entry_normal",
        &EntryOf::<C>::new_normal(log_id(2, 3, 6), "hello".to_string()),
    );
    write(
        dir,
        "entry_membership",
        &EntryOf::<C>::new_membership(log_id(2, 3, 7), membership()),
    );

    let meta = SnapshotMetaOf::<C> {
        last_log_id: Some(log_id(2, 3, 7)),
        last_membership: stored_membership(),
    };
    write(dir, "snapshot_meta", &meta);
}
