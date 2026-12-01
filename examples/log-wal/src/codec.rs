//! Codec wrappers that give openraft types the `codeq::Codec` impl that
//! `raft_log` requires.
//!
//! `raft_log` writes every value through `codeq::Encode` and reads it back
//! through `codeq::Decode`. openraft types do not implement those traits, and
//! neither crate can add the impl, so this module wraps the values in local
//! types.
//!
//! The wrappers encode with MessagePack. A `raft_log` record sits in a stream
//! that holds more records after it, so the decoder must stop at the end of one
//! value instead of reading to the end of the stream. MessagePack is
//! self-delimiting and does stop there.

use std::any::type_name;
use std::cmp::Ordering;
use std::io;

use openraft::RaftTypeConfig;
use openraft::alias::VoteOf;
use openraft::vote::RaftVote;
use raft_log::codeq::Decode;
use raft_log::codeq::Encode;
use raft_log::codeq::OffsetWriter;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Codec wrapper that adds `Encode` and `Decode` to a foreign type.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct MsgPack<T>(pub T);

impl<T> MsgPack<T>
where T: Serialize
{
    /// The number of bytes [`Encode::encode`] writes for this value.
    ///
    /// `raft_log` bounds its payload cache with this number, so it has to
    /// follow the real size of the value. A serde value carries no length to
    /// read off, so this encodes into [`io::sink`] and counts the bytes.
    pub fn encoded_len(&self) -> u64 {
        let res = encode_msgpack(&self.0, io::sink());

        match res {
            Ok(len) => len as u64,
            Err(e) => {
                // `raft_log` measures a payload only after `Encode::encode`
                // wrote the same value to the WAL, so this cannot be reached
                // from the store. Report zero rather than abort a cache
                // accounting update.
                tracing::warn!("log-wal: cannot measure {}: {e}", type_name::<T>());
                0
            }
        }
    }
}

impl<T> Encode for MsgPack<T>
where T: Serialize
{
    fn encode<W: io::Write>(&self, w: W) -> Result<usize, io::Error> {
        encode_msgpack(&self.0, w)
    }
}

impl<T> Decode for MsgPack<T>
where T: DeserializeOwned
{
    fn decode<R: io::Read>(r: R) -> Result<Self, io::Error> {
        let value = decode_msgpack(r)?;
        Ok(MsgPack(value))
    }
}

/// Codec wrapper for the vote.
///
/// The vote needs its own wrapper because `raft_log::Types::Vote` requires
/// `PartialOrd`, and openraft's `RaftVote` does not have `PartialOrd` as a
/// supertrait. `RaftVote::partial_cmp` provides the same order, so this wrapper
/// forwards to it.
///
/// Equality follows the same comparison: two wrappers are equal exactly when
/// `RaftVote::partial_cmp` returns `Some(Ordering::Equal)`, as the
/// `PartialOrd` contract requires. The vote's own `PartialEq` may disagree with
/// that comparison: the default `RaftVote::partial_cmp` reads only the leader ID
/// and whether the vote is committed, while a custom vote type may also compare
/// other fields, such as storage metadata. Two such votes that differ only in
/// those fields are unequal as votes but equal as wrappers.
#[derive(Debug, Clone)]
pub struct MsgPackVote<C: RaftTypeConfig>(pub VoteOf<C>);

impl<C> PartialEq for MsgPackVote<C>
where C: RaftTypeConfig
{
    fn eq(&self, other: &Self) -> bool {
        RaftVote::partial_cmp(&self.0, &other.0) == Some(Ordering::Equal)
    }
}

impl<C> Eq for MsgPackVote<C> where C: RaftTypeConfig {}

impl<C: RaftTypeConfig> PartialOrd for MsgPackVote<C> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        RaftVote::partial_cmp(&self.0, &other.0)
    }
}

impl<C: RaftTypeConfig> Encode for MsgPackVote<C> {
    fn encode<W: io::Write>(&self, w: W) -> Result<usize, io::Error> {
        encode_msgpack(&self.0, w)
    }
}

impl<C: RaftTypeConfig> Decode for MsgPackVote<C> {
    fn decode<R: io::Read>(r: R) -> Result<Self, io::Error> {
        let vote = decode_msgpack(r)?;
        Ok(MsgPackVote(vote))
    }
}

/// Encode one value as MessagePack and return the number of bytes written.
fn encode_msgpack<T, W>(value: &T, mut w: W) -> Result<usize, io::Error>
where
    T: Serialize,
    W: io::Write,
{
    let mut offset_writer = OffsetWriter::new(&mut w);

    rmp_serde::encode::write_named(&mut offset_writer, value).map_err(|e| {
        let msg = format!("{e}; when:(encode {})", type_name::<T>());
        io::Error::new(io::ErrorKind::InvalidData, msg)
    })?;

    Ok(offset_writer.offset())
}

/// Decode one MessagePack value, leaving the rest of the stream untouched.
fn decode_msgpack<T, R>(r: R) -> Result<T, io::Error>
where
    T: DeserializeOwned,
    R: io::Read,
{
    rmp_serde::decode::from_read(r).map_err(|e| {
        // An incomplete record at the tail of the WAL surfaces as a read
        // error. `raft_log` distinguishes it from corrupt data by the error
        // kind, so the kind is carried over instead of being flattened.
        let kind = match &e {
            rmp_serde::decode::Error::InvalidMarkerRead(io_err) => io_err.kind(),
            rmp_serde::decode::Error::InvalidDataRead(io_err) => io_err.kind(),
            _ => io::ErrorKind::InvalidData,
        };

        let msg = format!("{e}; when:(decode {})", type_name::<T>());
        io::Error::new(kind, msg)
    })
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;
    use std::fmt;

    use openraft::impls::leader_id_std::LeaderId;
    use openraft::vote::RaftLeaderId;
    use openraft::vote::RaftVote;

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
}
