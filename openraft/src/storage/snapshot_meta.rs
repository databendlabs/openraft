use std::fmt;

use display_more::DisplayOptionExt;
use openraft_macros::since;

use crate::StoredMembership;
use crate::log_id::LogId;
use crate::membership::RaftMembership;
use crate::storage::SnapshotSignature;
use crate::timestamp::RaftTimestamp;
use crate::vote::RaftCommittedLeaderId;

/// The metadata of a snapshot.
///
/// Including the last log id that is included in this snapshot, the last membership included, and
/// the greatest timestamp of the included entries.
///
/// # Compatibility with 0.9
///
/// Before 0.10.0 this type also carried a `snapshot_id`, declared last. It identified a transfer,
/// not the snapshot: two snapshots at the same `last_log_id` cover the same state, even when they
/// differ in bytes. The id now lives on the wire, in
/// `openraft_legacy::network_v1::SnapshotMeta`, the metadata type of the chunked v1 protocol,
/// which keeps the full 0.9 layout.
///
/// Dropping it from the serialized form as well would have broken stored 0.9 data. A positional
/// format (`bincode`, `postcard`, `rmp-serde::to_vec`) encodes a struct as a bare sequence with no
/// field names, so two fields cannot be read off a three-element record. Worse, when this type is
/// nested in a larger struct, some of those formats misparse it *silently*: the leftover
/// `snapshot_id` bytes get consumed as the enclosing struct's next field, with no error.
///
/// So the slot is reserved rather than removed. This type serializes as three fields, the third
/// being an always-empty `snapshot_id`, and ignores that field when reading. 0.9 and 0.10 data are
/// therefore interchangeable in both directions, under named and positional formats alike.
///
/// # Compatibility with 0.10.2
///
/// `T`, the timestamp type of the config, was added in 0.10.3. It defaults to [`NoTimestamp`], so
/// `SnapshotMeta<CLID, Mem>` names the metadata of a config without timestamps.
///
/// `last_timestamp` was added in 0.10.3 too. A config whose timestamp type is [`NoTimestamp`] has
/// no timestamp to record: its metadata is written and read in the three-field layout above, so its
/// serialized form is unchanged in every format. With any other timestamp type, a fourth field,
/// `last_timestamp`, follows `snapshot_id`. A named format, such as JSON, reads a record without
/// it as the default; a positional one cannot. See
/// [`RaftTypeConfig::Timestamp`](crate::RaftTypeConfig::Timestamp) for what switching a running
/// cluster from `NoTimestamp` affects.
///
/// [`NoTimestamp`]: crate::impls::NoTimestamp
#[since(
    version = "0.10.3",
    change = "added the timestamp type `T`, which defaults to `NoTimestamp`, and `last_timestamp`"
)]
#[since(version = "0.10.0", change = "removed `snapshot_id`")]
#[since(version = "0.10.0", change = "from `SnapshotMeta<C>` to `SnapshotMeta<CLID, Mem>`")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Deserialize),
    serde(bound = "", from = "SnapshotMetaWire<CLID, Mem, T>")
)]
pub struct SnapshotMeta<CLID, Mem, T = crate::impls::NoTimestamp>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    /// Log entries up to which this snapshot includes, inclusive.
    pub last_log_id: Option<LogId<CLID>>,

    /// The last applied membership config.
    pub last_membership: StoredMembership<CLID, Mem>,

    /// The greatest timestamp of the entries this snapshot includes, the default if none carries
    /// one.
    ///
    /// The state machine sets it when it builds the snapshot, from the timestamps of the entries
    /// it applied. When a node starts or installs the snapshot, it raises the greatest timestamp
    /// it knows of to this one, so that as leader it does not stamp a lower one.
    pub last_timestamp: T,
}

/// The serialized layout of [`SnapshotMeta`]: the three fields of 0.9 and 0.10.2, with the
/// `snapshot_id` slot, then `last_timestamp`.
///
/// `snapshot_id` is written always-empty and ignored on read; see the compatibility note on
/// [`SnapshotMeta`]. A record without `last_timestamp` reads it as the default: the record of a
/// config whose timestamp type is [`NoTimestamp`](crate::impls::NoTimestamp) has none, and a
/// positional format reads a `NoTimestamp` from no bytes.
///
/// Renamed to `SnapshotMeta`, the name the serializer writes and 0.9 derived, so that a format
/// that checks struct names on read, such as RON with `struct_names`, accepts the record.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
#[serde(bound = "", rename = "SnapshotMeta")]
struct SnapshotMetaWire<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    last_log_id: Option<LogId<CLID>>,

    last_membership: StoredMembership<CLID, Mem>,

    /// Reserved. Cannot be [`serde::de::IgnoredAny`]: that requires `deserialize_any`, which a
    /// positional format cannot provide.
    #[serde(default)]
    #[allow(dead_code)]
    snapshot_id: crate::SnapshotId,

    #[serde(default)]
    last_timestamp: T,
}

#[cfg(feature = "serde")]
impl<CLID, Mem, T> From<SnapshotMetaWire<CLID, Mem, T>> for SnapshotMeta<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn from(wire: SnapshotMetaWire<CLID, Mem, T>) -> Self {
        SnapshotMeta {
            last_log_id: wire.last_log_id,
            last_membership: wire.last_membership,
            last_timestamp: wire.last_timestamp,
        }
    }
}

/// Hand-written rather than `#[serde(into = "SnapshotMetaWire<CLID, Mem, T>")]`, which would
/// require `Self: Clone` and thus narrow this impl to `Mem: Clone`, and so that a config whose
/// timestamp type is [`NoTimestamp`](crate::impls::NoTimestamp) writes the three-field layout.
#[cfg(feature = "serde")]
impl<CLID, Mem, T> serde::Serialize for SnapshotMeta<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: serde::Serializer {
        use serde::ser::SerializeStruct;

        // The field count is the compatibility contract: it must stay 3 without timestamps.
        let with_timestamp = std::any::TypeId::of::<T>() != std::any::TypeId::of::<crate::impls::NoTimestamp>();
        let len = if with_timestamp { 4 } else { 3 };

        let mut s = serializer.serialize_struct("SnapshotMeta", len)?;
        s.serialize_field("last_log_id", &self.last_log_id)?;
        s.serialize_field("last_membership", &self.last_membership)?;
        s.serialize_field("snapshot_id", "")?;
        if with_timestamp {
            s.serialize_field("last_timestamp", &self.last_timestamp)?;
        }
        s.end()
    }
}

impl<CLID, Mem, T> Default for SnapshotMeta<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn default() -> Self {
        Self {
            last_log_id: None,
            last_membership: StoredMembership::default(),
            last_timestamp: T::default(),
        }
    }
}

/// Shows `last_timestamp` only when it is not the default, so a config without timestamps logs as
/// before.
impl<CLID, Mem, T> fmt::Display for SnapshotMeta<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{{last_log:{}, last_membership: {}",
            self.last_log_id.display(),
            self.last_membership
        )?;
        if self.last_timestamp != T::default() {
            write!(f, ", last_timestamp: {}", self.last_timestamp)?;
        }
        write!(f, "}}")
    }
}

impl<CLID, Mem, T> SnapshotMeta<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    /// Get the signature of this snapshot metadata for comparison and identification.
    pub fn signature(&self) -> SnapshotSignature<CLID> {
        SnapshotSignature {
            last_log_id: self.last_log_id.clone(),
            last_membership_log_id: self.last_membership.log_id().as_ref().map(|x| Box::new(x.clone())),
        }
    }

    /// Returns a ref to the id of the last log that is included in this snapshot.
    pub fn last_log_id(&self) -> Option<&LogId<CLID>> {
        self.last_log_id.as_ref()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_last_log_id() {
        use crate::engine::testing::UTConfig;
        use crate::engine::testing::log_id;
        use crate::type_config::alias::SnapshotMetaOf;

        let meta = SnapshotMetaOf::<UTConfig> {
            last_log_id: Some(log_id(1, 2, 3)),
            last_membership: Default::default(),
            last_timestamp: Default::default(),
        };
        assert_eq!(Some(&log_id(1, 2, 3)), meta.last_log_id());
    }

    /// Covers the field names and order, the empty `snapshot_id` that is written, and that a 0.9
    /// id is ignored on read. JSON drops the struct name, so this test does not cover it.
    #[cfg(feature = "serde")]
    #[test]
    fn test_snapshot_meta_serde() {
        use maplit::btreeset;

        use crate::Membership;
        use crate::StoredMembership;
        use crate::engine::testing::UTConfig;
        use crate::engine::testing::log_id;
        use crate::type_config::alias::SnapshotMetaOf;

        let meta = SnapshotMetaOf::<UTConfig> {
            last_log_id: Some(log_id(1, 2, 3)),
            last_membership: StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
            last_timestamp: Default::default(),
        };

        // Three fields, the last an empty `snapshot_id`. The count is the compatibility
        // contract: a positional format (bincode, postcard) encodes only the count, so this
        // assertion is what keeps 0.9 data readable there too.
        let want = r#"{"last_log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"last_membership":{"log_id":{"leader_id":{"term":4,"node_id":5},"index":6},"membership":{"configs":[[1,2]],"nodes":{"1":null,"2":null}}},"snapshot_id":""}"#;

        assert_eq!(want, serde_json::to_string(&meta).unwrap());
        assert_eq!(meta, serde_json::from_str::<SnapshotMetaOf<UTConfig>>(want).unwrap());

        // Data written by openraft 0.9, when `snapshot_id` was still a field of `SnapshotMeta`,
        // deserializes to the same value; the id is ignored.
        let v09 = r#"{"last_log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"last_membership":{"log_id":{"leader_id":{"term":4,"node_id":5},"index":6},"membership":{"configs":[[1,2]],"nodes":{"1":null,"2":null}}},"snapshot_id":"1-2-3-4"}"#;

        assert_eq!(meta, serde_json::from_str::<SnapshotMetaOf<UTConfig>>(v09).unwrap());
    }

    /// Covers the outer struct name, which JSON and bincode drop: RON with `struct_names` writes
    /// the name and rejects a mismatch on read. The JSON test above pins the fields.
    #[cfg(feature = "serde")]
    #[test]
    fn test_snapshot_meta_serde_struct_name() {
        use maplit::btreeset;
        use ron::ser::PrettyConfig;

        use crate::Membership;
        use crate::StoredMembership;
        use crate::engine::testing::UTConfig;
        use crate::engine::testing::log_id;
        use crate::type_config::alias::SnapshotMetaOf;

        let meta = SnapshotMetaOf::<UTConfig> {
            last_log_id: Some(log_id(1, 2, 3)),
            last_membership: StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
            last_timestamp: Default::default(),
        };

        // The record is written as `SnapshotMeta` and reads back to the complete value.
        let named = ron::ser::to_string_pretty(&meta, PrettyConfig::new().struct_names(true)).unwrap();

        assert!(named.starts_with("SnapshotMeta("), "written as: {named}");
        assert_eq!(meta, ron::from_str::<SnapshotMetaOf<UTConfig>>(&named).unwrap());

        // A named record in the 0.9 layout, with a nonempty `snapshot_id`, reads as the same
        // value; the id is ignored.
        let v09 = r#"SnapshotMeta(
            last_log_id: Some(LogId(leader_id: LeaderId(term: 1, node_id: 2), index: 3)),
            last_membership: StoredMembership(
                log_id: Some(LogId(leader_id: LeaderId(term: 4, node_id: 5), index: 6)),
                membership: Membership(configs: [[1, 2]], nodes: {1: (), 2: ()}),
            ),
            snapshot_id: "1-2-3-4",
        )"#;

        assert_eq!(meta, ron::from_str::<SnapshotMetaOf<UTConfig>>(v09).unwrap());
    }

    /// A config without timestamps writes the bincode bytes of the 0.10.2 layout, and reads them
    /// back without consuming the bytes of a field that follows.
    #[cfg(feature = "serde")]
    #[test]
    fn test_snapshot_meta_without_timestamps_keeps_its_bincode_layout() {
        use maplit::btreeset;

        use crate::Membership;
        use crate::StoredMembership;
        use crate::engine::testing::UTConfig;
        use crate::engine::testing::log_id;
        use crate::type_config::alias::SnapshotMetaOf;

        let meta = SnapshotMetaOf::<UTConfig> {
            last_log_id: Some(log_id(1, 2, 3)),
            last_membership: StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
            last_timestamp: Default::default(),
        };

        // bincode writes a struct as the tuple of its fields.
        let v0102 = bincode::serialize(&(&meta.last_log_id, &meta.last_membership, "")).unwrap();
        assert_eq!(v0102, bincode::serialize(&meta).unwrap());

        let bytes = bincode::serialize(&(&meta, 7u8)).unwrap();
        let got: (SnapshotMetaOf<UTConfig>, u8) = bincode::deserialize(&bytes).unwrap();
        assert_eq!((meta, 7), got);
    }

    /// With a timestamp type, `last_timestamp` is a fourth field after `snapshot_id`. JSON reads a
    /// record without it, written by a config without timestamps or by an earlier version, as the
    /// default.
    #[cfg(feature = "serde")]
    #[test]
    fn test_snapshot_meta_serde_with_a_timestamp() {
        use maplit::btreeset;

        use super::SnapshotMeta;
        use crate::Membership;
        use crate::StoredMembership;
        use crate::engine::testing::UTConfig;
        use crate::engine::testing::log_id;
        use crate::type_config::alias::CommittedLeaderIdOf;
        use crate::type_config::alias::MembershipOf;

        type Meta = SnapshotMeta<CommittedLeaderIdOf<UTConfig>, MembershipOf<UTConfig>, u64>;

        let meta = Meta {
            last_log_id: Some(log_id(1, 2, 3)),
            last_membership: StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
            last_timestamp: 1_000,
        };
        let none = Meta {
            last_timestamp: 0,
            ..meta.clone()
        };

        let want = r#"{"last_log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"last_membership":{"log_id":{"leader_id":{"term":4,"node_id":5},"index":6},"membership":{"configs":[[1,2]],"nodes":{"1":null,"2":null}}},"snapshot_id":"","last_timestamp":1000}"#;
        assert_eq!(want, serde_json::to_string(&meta).unwrap());
        assert_eq!(meta, serde_json::from_str::<Meta>(want).unwrap());

        let without = r#"{"last_log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"last_membership":{"log_id":{"leader_id":{"term":4,"node_id":5},"index":6},"membership":{"configs":[[1,2]],"nodes":{"1":null,"2":null}}},"snapshot_id":""}"#;
        assert_eq!(none, serde_json::from_str::<Meta>(without).unwrap());

        // A positional format reads back exactly the bytes it wrote, with or without a timestamp.
        for meta in [meta, none] {
            let bytes = bincode::serialize(&(&meta, 7u8)).unwrap();
            let got: (Meta, u8) = bincode::deserialize(&bytes).unwrap();
            assert_eq!((meta, 7), got);
        }
    }

    /// A config without timestamps reads the metadata of one with them in a human-readable format,
    /// skipping `last_timestamp` as 0.10.2 did, so a rolling switch from `NoTimestamp` works there.
    #[cfg(feature = "serde")]
    #[test]
    fn test_snapshot_meta_without_timestamps_reads_one_with_a_timestamp() {
        use maplit::btreeset;

        use super::SnapshotMeta;
        use crate::Membership;
        use crate::StoredMembership;
        use crate::engine::testing::UTConfig;
        use crate::engine::testing::log_id;
        use crate::type_config::alias::CommittedLeaderIdOf;
        use crate::type_config::alias::MembershipOf;
        use crate::type_config::alias::SnapshotMetaOf;

        type WithTimestamp = SnapshotMeta<CommittedLeaderIdOf<UTConfig>, MembershipOf<UTConfig>, u64>;

        let with = WithTimestamp {
            last_log_id: Some(log_id(1, 2, 3)),
            last_membership: StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
            last_timestamp: 1_000,
        };
        let want = SnapshotMetaOf::<UTConfig> {
            last_log_id: with.last_log_id,
            last_membership: with.last_membership.clone(),
            last_timestamp: Default::default(),
        };

        let json = serde_json::to_string(&with).unwrap();
        assert!(json.ends_with(r#""last_timestamp":1000}"#), "{json}");
        assert_eq!(want, serde_json::from_str::<SnapshotMetaOf<UTConfig>>(&json).unwrap());

        let ron = ron::to_string(&with).unwrap();
        assert_eq!(want, ron::from_str::<SnapshotMetaOf<UTConfig>>(&ron).unwrap(), "{ron}");
    }

    /// Without its timestamp type, `SnapshotMeta` names the metadata of a config without
    /// timestamps, and `Snapshot` its snapshot.
    #[test]
    fn test_timestamp_type_defaults_to_no_timestamp() {
        use super::SnapshotMeta;
        use crate::engine::testing::UTConfig;
        use crate::storage::Snapshot;
        use crate::type_config::alias::CommittedLeaderIdOf;
        use crate::type_config::alias::MembershipOf;
        use crate::type_config::alias::SnapshotMetaOf;
        use crate::type_config::alias::SnapshotOf;

        type Clid = CommittedLeaderIdOf<UTConfig>;
        type Mem = MembershipOf<UTConfig>;

        let meta: SnapshotMeta<Clid, Mem> = SnapshotMetaOf::<UTConfig>::default();
        let _snapshot: Snapshot<Clid, Mem, ()> = SnapshotOf::<UTConfig, ()> { meta, snapshot: () };
    }

    /// `Display` shows `last_timestamp` only when it is not the default.
    #[test]
    fn test_snapshot_meta_display() {
        use super::SnapshotMeta;
        use crate::engine::testing::UTConfig;
        use crate::engine::testing::log_id;
        use crate::type_config::alias::CommittedLeaderIdOf;
        use crate::type_config::alias::MembershipOf;

        type Meta = SnapshotMeta<CommittedLeaderIdOf<UTConfig>, MembershipOf<UTConfig>, u64>;

        let none = Meta {
            last_log_id: Some(log_id(1, 2, 3)),
            ..Default::default()
        };
        let some = Meta {
            last_timestamp: 1_000,
            ..none.clone()
        };

        let without = none.to_string();
        assert!(!without.contains("last_timestamp"), "{without}");

        let prefix = without.strip_suffix('}').unwrap();
        assert_eq!(format!("{prefix}, last_timestamp: 1000}}"), some.to_string());
    }
}
