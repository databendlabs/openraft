use std::fmt;

use display_more::DisplayOptionExt;
use openraft_macros::since;

use crate::StoredMembership;
use crate::impls::Entry;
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
/// A config whose timestamp type is [`NoTimestamp`] keeps the three-field layout above. With any
/// other timestamp type, `last_timestamp` and `last_membership_timestamp` follow `snapshot_id`.
/// A named format, such as JSON, reads missing timestamps as the default; a positional format
/// without a field count cannot. See
/// [`RaftTypeConfig::Timestamp`](crate::RaftTypeConfig::Timestamp) for what switching a running
/// cluster from `NoTimestamp` affects.
///
/// [`NoTimestamp`]: crate::impls::NoTimestamp
#[since(
    version = "0.10.3",
    change = "stores the last log and membership as timestamped entries"
)]
#[since(
    version = "0.10.3",
    change = "added the timestamp type `T`, which defaults to `NoTimestamp`"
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
    last_log: Option<Entry<CLID, (), T>>,
    last_membership: LastMembership<CLID, Mem, T>,
}

/// The old wire layout supports a membership without a log ID, even if it is not the default.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LastMembership<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    Entry(Entry<CLID, Mem, T>),
    WithoutLogId { membership: Mem, timestamp: T },
}

/// The serialized layout of [`SnapshotMeta`]: the three fields of 0.9 and 0.10.2, with the
/// `snapshot_id` slot, then the two timestamps.
///
/// `snapshot_id` is written always-empty and ignored on read; see [`SnapshotMeta`]. A positional
/// format reads [`NoTimestamp`](crate::impls::NoTimestamp) from no bytes.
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

    #[serde(default)]
    last_membership_timestamp: T,
}

#[cfg(feature = "serde")]
impl<CLID, Mem, T> From<SnapshotMetaWire<CLID, Mem, T>> for SnapshotMeta<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn from(wire: SnapshotMetaWire<CLID, Mem, T>) -> Self {
        Self::from_parts(
            wire.last_log_id,
            wire.last_membership,
            wire.last_timestamp,
            wire.last_membership_timestamp,
        )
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
        let len = if with_timestamp { 5 } else { 3 };

        let mut s = serializer.serialize_struct("SnapshotMeta", len)?;
        s.serialize_field("last_log_id", &self.last_log_id())?;
        s.serialize_field("last_membership", &self.stored_membership())?;
        s.serialize_field("snapshot_id", "")?;
        if with_timestamp {
            match self.last_timestamp() {
                Some(timestamp) => s.serialize_field("last_timestamp", timestamp)?,
                None => s.serialize_field("last_timestamp", &T::default())?,
            }
            s.serialize_field("last_membership_timestamp", self.last_membership_timestamp())?;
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
        Self::new(None, None)
    }
}

/// Shows only non-default timestamps, so a config without timestamps logs as before.
impl<CLID, Mem, T> fmt::Display for SnapshotMeta<CLID, Mem, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (membership_log_id, membership) = self.membership_parts();
        write!(
            f,
            "{{last_log:{}, last_membership: {{log_id:{}, {}}}",
            self.last_log_id().display(),
            membership_log_id.display(),
            membership
        )?;
        if let Some(timestamp) = self.last_timestamp()
            && *timestamp != T::default()
        {
            write!(f, ", last_timestamp: {timestamp}")?;
        }
        if *self.last_membership_timestamp() != T::default() {
            write!(f, ", last_membership_timestamp: {}", self.last_membership_timestamp())?;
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
    /// Build metadata from the last log and last membership. The last log carries the greatest
    /// timestamp of the included entries, not necessarily its own timestamp.
    #[since(version = "0.10.3")]
    pub fn new(last_log: Option<Entry<CLID, (), T>>, last_membership: Option<Entry<CLID, Mem, T>>) -> Self {
        let last_membership = match last_membership {
            Some(entry) => LastMembership::Entry(entry),
            None => LastMembership::WithoutLogId {
                membership: Mem::default(),
                timestamp: T::default(),
            },
        };
        Self {
            last_log,
            last_membership,
        }
    }

    /// Build metadata from applied state without timestamps.
    #[since(version = "0.10.3")]
    pub fn from_applied_state(last_log_id: Option<LogId<CLID>>, last_membership: StoredMembership<CLID, Mem>) -> Self {
        Self::from_parts(last_log_id, last_membership, T::default(), T::default())
    }

    /// Build metadata from separate log IDs, membership and timestamps, including older records
    /// that have no log ID for their membership. An empty snapshot has no last log ID, so it
    /// ignores `last_timestamp`.
    #[since(version = "0.10.3")]
    pub fn from_parts(
        last_log_id: Option<LogId<CLID>>,
        last_membership: StoredMembership<CLID, Mem>,
        last_timestamp: T,
        last_membership_timestamp: T,
    ) -> Self {
        let last_log = last_log_id.map(|log_id| Entry {
            log_id,
            payload: (),
            timestamp: last_timestamp,
        });
        let (membership_log_id, membership) = last_membership.into_parts();
        let last_membership = match membership_log_id {
            Some(log_id) => LastMembership::Entry(Entry {
                log_id,
                payload: membership,
                timestamp: last_membership_timestamp,
            }),
            None => LastMembership::WithoutLogId {
                membership,
                timestamp: last_membership_timestamp,
            },
        };
        Self {
            last_log,
            last_membership,
        }
    }

    /// Get the signature of this snapshot metadata for comparison and identification.
    pub fn signature(&self) -> SnapshotSignature<CLID> {
        SnapshotSignature {
            last_log_id: self.last_log_id().cloned(),
            last_membership_log_id: self.last_membership().map(|entry| Box::new(entry.log_id.clone())),
        }
    }

    /// Returns the last log position and its prefix timestamp, if the snapshot has a log ID.
    #[since(version = "0.10.3")]
    pub fn last_log(&self) -> Option<&Entry<CLID, (), T>> {
        self.last_log.as_ref()
    }

    /// Returns a ref to the id of the last log that is included in this snapshot.
    pub fn last_log_id(&self) -> Option<&LogId<CLID>> {
        self.last_log().map(|entry| &entry.log_id)
    }

    /// Returns the greatest timestamp of the included entries: `None` for an empty snapshot,
    /// or `Some` with the default timestamp if no included entry carries one.
    #[since(version = "0.10.3")]
    pub fn last_timestamp(&self) -> Option<&T> {
        self.last_log().map(|entry| &entry.timestamp)
    }

    /// Returns the last applied membership entry, if the membership has a log ID.
    #[since(version = "0.10.3")]
    pub fn last_membership(&self) -> Option<&Entry<CLID, Mem, T>> {
        match &self.last_membership {
            LastMembership::Entry(entry) => Some(entry),
            LastMembership::WithoutLogId { .. } => None,
        }
    }

    /// Returns the timestamp recorded for the last membership, or the default if none was stored.
    #[since(version = "0.10.3")]
    pub fn last_membership_timestamp(&self) -> &T {
        match &self.last_membership {
            LastMembership::Entry(entry) => &entry.timestamp,
            LastMembership::WithoutLogId { timestamp, .. } => timestamp,
        }
    }

    /// Returns the last applied membership without its timestamp. This also preserves memberships
    /// without a log ID, which `last_membership()` does not return.
    #[since(version = "0.10.3")]
    pub fn stored_membership(&self) -> StoredMembership<CLID, Mem> {
        let (log_id, membership) = self.membership_parts();
        StoredMembership::new(log_id.cloned(), membership.clone())
    }

    fn membership_parts(&self) -> (Option<&LogId<CLID>>, &Mem) {
        match &self.last_membership {
            LastMembership::Entry(entry) => (Some(&entry.log_id), &entry.payload),
            LastMembership::WithoutLogId { membership, .. } => (None, membership),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_last_log_id() {
        use crate::engine::testing::UTConfig;
        use crate::engine::testing::log_id;
        use crate::type_config::alias::SnapshotMetaOf;

        let meta = SnapshotMetaOf::<UTConfig>::from_applied_state(Some(log_id(1, 2, 3)), Default::default());
        assert_eq!(Some(&log_id(1, 2, 3)), meta.last_log_id());
    }

    #[test]
    fn test_empty_snapshot_has_no_log_time() {
        use super::SnapshotMeta;
        use crate::engine::testing::UTConfig;
        use crate::type_config::alias::CommittedLeaderIdOf;
        use crate::type_config::alias::MembershipOf;

        type Meta = SnapshotMeta<CommittedLeaderIdOf<UTConfig>, MembershipOf<UTConfig>, u64>;

        let meta = Meta::from_parts(None, Default::default(), 1_000, 0);
        assert_eq!(Meta::default(), meta);
        assert_eq!(None, meta.last_log());
        assert_eq!(None, meta.last_timestamp());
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

        let meta = SnapshotMetaOf::<UTConfig>::from_applied_state(
            Some(log_id(1, 2, 3)),
            StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
        );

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

        let meta = SnapshotMetaOf::<UTConfig>::from_applied_state(
            Some(log_id(1, 2, 3)),
            StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
        );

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

        let meta = SnapshotMetaOf::<UTConfig>::from_applied_state(
            Some(log_id(1, 2, 3)),
            StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
        );

        // bincode writes a struct as the tuple of its fields.
        let v0102 = bincode::serialize(&(meta.last_log_id(), &meta.stored_membership(), "")).unwrap();
        assert_eq!(v0102, bincode::serialize(&meta).unwrap());

        let bytes = bincode::serialize(&(&meta, 7u8)).unwrap();
        let got: (SnapshotMetaOf<UTConfig>, u8) = bincode::deserialize(&bytes).unwrap();
        assert_eq!((meta, 7), got);
    }

    /// The 0.9 layout preserves a membership that has no log ID. MessagePack records the struct
    /// length, so check both the three-field encoding and decoding it instead of only round trips.
    #[cfg(feature = "serde")]
    #[test]
    fn test_snapshot_meta_keeps_unpositioned_membership() {
        use maplit::btreeset;

        use crate::Membership;
        use crate::StoredMembership;
        use crate::engine::testing::UTConfig;
        use crate::type_config::alias::LogIdOf;
        use crate::type_config::alias::SnapshotMetaOf;

        for membership in [
            Membership::default(),
            Membership::new_with_defaults(vec![btreeset! {1,2}], []),
        ] {
            let stored = StoredMembership::new(None, membership);
            let meta = SnapshotMetaOf::<UTConfig>::from_applied_state(None, stored.clone());
            assert!(meta.last_membership().is_none());
            assert_eq!(stored, meta.stored_membership());

            let legacy = (None::<LogIdOf<UTConfig>>, &stored, "old-snapshot");
            let bytes = rmp_serde::to_vec(&legacy).unwrap();
            assert_eq!(meta, rmp_serde::from_slice::<SnapshotMetaOf<UTConfig>>(&bytes).unwrap());
            let expected = rmp_serde::to_vec(&(legacy.0, legacy.1, "")).unwrap();
            assert_eq!(expected, rmp_serde::to_vec(&meta).unwrap());
        }
    }

    /// With a timestamp type, both timestamps follow `snapshot_id`. JSON reads a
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

        let meta = Meta::from_parts(
            Some(log_id(1, 2, 3)),
            StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
            1_000,
            750,
        );
        let none = Meta::from_parts(
            meta.last_log_id().cloned(),
            meta.stored_membership(),
            0,
            Default::default(),
        );

        let want = r#"{"last_log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"last_membership":{"log_id":{"leader_id":{"term":4,"node_id":5},"index":6},"membership":{"configs":[[1,2]],"nodes":{"1":null,"2":null}}},"snapshot_id":"","last_timestamp":1000,"last_membership_timestamp":750}"#;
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
    /// skipping timestamps as 0.10.2 did, so a rolling switch from `NoTimestamp` works there.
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

        let with = WithTimestamp::from_parts(
            Some(log_id(1, 2, 3)),
            StoredMembership::new(
                Some(log_id(4, 5, 6)),
                Membership::new_with_defaults(vec![btreeset! {1,2}], []),
            ),
            1_000,
            750,
        );
        let want =
            SnapshotMetaOf::<UTConfig>::from_applied_state(with.last_log_id().cloned(), with.stored_membership());

        let json = serde_json::to_string(&with).unwrap();
        assert!(
            json.ends_with(r#""last_timestamp":1000,"last_membership_timestamp":750}"#),
            "{json}"
        );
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

        let none = Meta::from_applied_state(Some(log_id(1, 2, 3)), Default::default());
        let some = Meta::from_parts(
            none.last_log_id().cloned(),
            none.stored_membership(),
            1_000,
            Default::default(),
        );

        let without = none.to_string();
        assert!(!without.contains("last_timestamp"), "{without}");

        let prefix = without.strip_suffix('}').unwrap();
        assert_eq!(format!("{prefix}, last_timestamp: 1000}}"), some.to_string());
    }
}
