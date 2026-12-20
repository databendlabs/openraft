//! The values, built with Openraft 0.9.26.

use std::io::Cursor;
use std::path::Path;

use maplit::btreemap;
use maplit::btreeset;
use openraft_v0_9_26::BasicNode;
use openraft_v0_9_26::CommittedLeaderId;
use openraft_v0_9_26::Entry;
use openraft_v0_9_26::EntryPayload;
use openraft_v0_9_26::LogId;
use openraft_v0_9_26::Membership;
use openraft_v0_9_26::SnapshotMeta;
use openraft_v0_9_26::StoredMembership;
use openraft_v0_9_26::Vote;

use crate::write;

openraft_v0_9_26::declare_raft_types!(pub GoldenConfig: D = String, R = String);

fn log_id(term: u64, node_id: u64, index: u64) -> LogId<u64> {
    LogId::new(CommittedLeaderId::new(term, node_id), index)
}

/// Voters 1, 2 and 3, and learner 4.
fn membership() -> Membership<u64, BasicNode> {
    let nodes = btreemap! {
        1 => BasicNode::new("n1"),
        2 => BasicNode::new("n2"),
        3 => BasicNode::new("n3"),
        4 => BasicNode::new("n4"),
    };
    Membership::new(vec![btreeset! {1, 2, 3}], nodes)
}

fn stored_membership() -> StoredMembership<u64, BasicNode> {
    StoredMembership::new(Some(log_id(1, 1, 1)), membership())
}

pub fn write_all(dir: &Path) {
    write(dir, "log_id", &log_id(2, 3, 5));
    write(dir, "vote", &Vote::<u64>::new(3, 1));
    write(dir, "vote_committed", &Vote::<u64>::new_committed(2, 3));
    write(dir, "stored_membership", &stored_membership());

    let blank = Entry::<GoldenConfig> {
        log_id: log_id(2, 3, 5),
        payload: EntryPayload::Blank,
    };
    write(dir, "entry_blank", &blank);

    let normal = Entry::<GoldenConfig> {
        log_id: log_id(2, 3, 6),
        payload: EntryPayload::Normal("hello".to_string()),
    };
    write(dir, "entry_normal", &normal);

    let membership = Entry::<GoldenConfig> {
        log_id: log_id(2, 3, 7),
        payload: EntryPayload::Membership(membership()),
    };
    write(dir, "entry_membership", &membership);

    let meta = SnapshotMeta {
        last_log_id: Some(log_id(2, 3, 7)),
        last_membership: stored_membership(),
        snapshot_id: "snap-1".to_string(),
    };
    write(dir, "snapshot_meta", &meta);
}
