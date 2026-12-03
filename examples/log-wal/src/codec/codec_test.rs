use std::cmp::Ordering;
use std::fmt;
use std::io;

use openraft::impls::leader_id_std::LeaderId;
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftVote;
use raft_log::codeq::Decode;
use raft_log::codeq::Encode;

use super::MsgPack;
use super::MsgPackVote;

openraft::declare_raft_types!(
    /// A type config with standard Raft leader IDs and [`MetaVote`] as its vote.
    MetaVoteConfig:
        LeaderId = LeaderId<u64, u64>,
        Vote = MetaVote,
);

/// A custom vote whose equality also compares `meta`, a field the Raft
/// protocol ignores, such as storage metadata.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct MetaVote {
    leader_id: LeaderId<u64, u64>,
    committed: bool,
    meta: u64,
}

impl MetaVote {
    /// Builds a vote for the leader ID `(term, node_id)` that carries `meta`.
    fn new(term: u64, node_id: u64, committed: bool, meta: u64) -> Self {
        Self {
            leader_id: LeaderId::new(term, node_id),
            committed,
            meta,
        }
    }
}

impl fmt::Display for MetaVote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let committed = if self.committed { "Q" } else { "-" };
        write!(f, "<{}:{}, meta={}>", self.leader_id, committed, self.meta)
    }
}

impl RaftVote for MetaVote {
    type LeaderId = LeaderId<u64, u64>;

    fn from_leader_id(leader_id: Self::LeaderId, committed: bool) -> Self {
        Self {
            leader_id,
            committed,
            meta: 0,
        }
    }

    fn leader_id(&self) -> &Self::LeaderId {
        &self.leader_id
    }

    fn is_committed(&self) -> bool {
        self.committed
    }
}

/// Votes that differ only in a field of the custom vote type are equal as
/// wrappers, as their comparison returns `Equal`.
#[test]
fn test_vote_eq_ignores_custom_vote_fields() {
    let a = MetaVote::new(2, 1, true, 7);
    let b = MetaVote::new(2, 1, true, 8);
    assert_ne!(a, b, "the custom vote type compares `meta` too");

    let a = MsgPackVote::<MetaVoteConfig>(a);
    let b = MsgPackVote::<MetaVoteConfig>(b);
    assert_eq!(a.partial_cmp(&b), Some(Ordering::Equal));
    assert_eq!(b.partial_cmp(&a), Some(Ordering::Equal));
    assert_eq!(a, b);
    assert_eq!(b, a);
}

/// Wrappers are equal exactly when their comparison returns `Equal`.
#[test]
fn test_vote_eq_agrees_with_partial_cmp() {
    let base = MsgPackVote::<MetaVoteConfig>(MetaVote::new(2, 1, false, 7));

    let cases = [
        ("other meta", MetaVote::new(2, 1, false, 8), Some(Ordering::Equal)),
        ("higher term", MetaVote::new(3, 1, false, 7), Some(Ordering::Less)),
        ("lower term", MetaVote::new(1, 1, false, 7), Some(Ordering::Greater)),
        ("committed", MetaVote::new(2, 1, true, 7), Some(Ordering::Less)),
        ("same term, other node", MetaVote::new(2, 2, false, 7), None),
        (
            "same term, other node, committed",
            MetaVote::new(2, 2, true, 7),
            Some(Ordering::Less),
        ),
    ];

    for (change, other, ordering) in cases {
        let other = MsgPackVote::<MetaVoteConfig>(other);
        let want_eq = ordering == Some(Ordering::Equal);

        assert_eq!(base.partial_cmp(&other), ordering, "{change}");
        assert_eq!(other.partial_cmp(&base), ordering.map(Ordering::reverse), "{change}");
        assert_eq!(base == other, want_eq, "{change}");
        assert_eq!(other == base, want_eq, "{change}");
    }
}

/// A record with a known MessagePack encoding.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Record {
    id: u64,
    name: String,
}

/// A value whose `Serialize` impl always fails.
struct Unserializable;

impl serde::Serialize for Unserializable {
    fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
    where S: serde::Serializer {
        Err(serde::ser::Error::custom("no serialized form"))
    }
}

/// A writer that accepts `capacity` bytes, then fails every write with `kind`.
struct FailingWriter {
    capacity: usize,
    kind: io::ErrorKind,
}

impl io::Write for FailingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.capacity == 0 {
            return Err(io::Error::new(self.kind, "injected write failure"));
        }
        let n = buf.len().min(self.capacity);
        self.capacity -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A value encodes as a MessagePack map keyed by field name, and both
/// `encode` and `encoded_len` report its byte length.
#[test]
fn test_encode_bytes_and_len() -> Result<(), io::Error> {
    let value = MsgPack(Record {
        id: 300,
        name: "ab".to_string(),
    });

    let mut buf = Vec::new();
    let n = value.encode(&mut buf)?;

    // fixmap of 2 entries; "id": u16 300; "name": "ab".
    let want = b"\x82\xa2id\xcd\x01\x2c\xa4name\xa2ab";
    assert_eq!(buf, want);
    assert_eq!(n, want.len());
    assert_eq!(value.encoded_len(), want.len() as u64);
    assert_eq!(MsgPack::<Record>::decode(&buf[..])?, value);
    Ok(())
}

/// A value that cannot be serialized is reported as invalid data.
#[test]
fn test_encode_unserializable_value_is_invalid_data() {
    let err = MsgPack(Unserializable).encode(Vec::new()).unwrap_err();

    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    let msg = err.to_string();
    assert!(msg.contains("no serialized form"), "{msg}");
    assert!(msg.contains("when:(encode "), "{msg}");
    assert!(msg.ends_with("::Unserializable)"), "{msg}");
}

/// A failed write keeps the writer's error kind and message, whether the
/// marker or the data after it fails.
#[test]
fn test_encode_keeps_writer_error_kind() {
    // 300 encodes as the marker 0xcd followed by two data bytes.
    let cases = [
        ("marker", 0, io::ErrorKind::PermissionDenied),
        ("data", 1, io::ErrorKind::BrokenPipe),
    ];

    for (failed_part, capacity, kind) in cases {
        let err = MsgPack(300u64).encode(FailingWriter { capacity, kind }).unwrap_err();

        assert_eq!(err.kind(), kind, "{failed_part}");
        let msg = err.to_string();
        assert!(msg.contains("injected write failure"), "{failed_part}: {msg}");
        assert!(msg.contains("when:(encode u64)"), "{failed_part}: {msg}");
    }
}
