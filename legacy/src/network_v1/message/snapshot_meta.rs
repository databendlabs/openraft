use std::fmt;

use display_more::DisplayOptionExt;
use openraft::RaftTypeConfig;
use openraft::SnapshotId;
use openraft::type_config::alias::AtLogPositionOf;
use openraft::type_config::alias::LogIdOf;
use openraft::type_config::alias::SnapshotMetaOf;
use openraft::type_config::alias::SnapshotSignatureOf;
use openraft::type_config::alias::StoredMembershipOf;
use openraft::type_config::alias::TimestampOf;
use openraft_macros::since;

use crate::network_v1::InstallSnapshotError;

/// The metadata of a snapshot in the chunked v1 snapshot protocol.
///
/// This is the 0.9 `openraft::SnapshotMeta`, kept with its exact 0.9 serialized layout —
/// `snapshot_id` included — so that [`InstallSnapshotRequest`] stays wire-compatible with 0.9
/// peers: a 0.9 receiver reads the transfer id from this position.
///
/// The 0.10 [`SnapshotMeta`](openraft::storage::SnapshotMeta) no longer carries the id, because
/// it identifies a transfer rather than a snapshot; see its compatibility note. [`Self::new()`]
/// combines that metadata with a transfer id on the sending side, and [`Self::into_meta()`]
/// drops the id again on the receiving side.
///
/// `last_timestamp` and `last_membership_timestamp` follow `snapshot_id`, as in the 0.10
/// [`SnapshotMeta`](openraft::storage::SnapshotMeta), and are written only when the timestamp type
/// of the config is not [`NoTimestamp`]. A config without timestamps therefore keeps the 0.9
/// layout. A config with them changes the serialized form; see [`RaftTypeConfig::Timestamp`] for
/// switching a running cluster.
///
/// [`InstallSnapshotRequest`]: crate::network_v1::InstallSnapshotRequest
/// [`NoTimestamp`]: openraft::impls::NoTimestamp
#[since(
    version = "0.10.3",
    change = "added `last_timestamp` and `last_membership_timestamp`"
)]
#[since(
    version = "0.10.0",
    change = "split from `openraft::storage::SnapshotMeta` to keep the 0.9 wire layout"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize), serde(bound = ""))]
pub struct SnapshotMeta<C>
where C: RaftTypeConfig
{
    /// Log entries up to which this snapshot includes, inclusive.
    pub last_log_id: Option<LogIdOf<C>>,

    /// The last applied membership config.
    pub last_membership: StoredMembershipOf<C>,

    /// To identify a snapshot when transferring.
    ///
    /// Caveat: even when two snapshots are built with the same `last_log_id`, they still could
    /// be different in bytes.
    pub snapshot_id: SnapshotId,

    /// The greatest timestamp of the entries this snapshot includes, the default if none carries
    /// one; see [`SnapshotMeta::last_timestamp()`](openraft::storage::SnapshotMeta::last_timestamp).
    ///
    /// A record without it, such as one from 0.9, reads it as the default.
    #[cfg_attr(feature = "serde", serde(default))]
    pub last_timestamp: TimestampOf<C>,

    /// The timestamp of the last membership entry, or the default if none was stored.
    #[cfg_attr(feature = "serde", serde(default))]
    pub last_membership_timestamp: TimestampOf<C>,
}

/// Hand-written, so that a config whose timestamp type is
/// [`NoTimestamp`](openraft::impls::NoTimestamp) writes the three fields of the 0.9 layout.
#[cfg(feature = "serde")]
impl<C> serde::Serialize for SnapshotMeta<C>
where C: RaftTypeConfig
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: serde::Serializer {
        use serde::ser::SerializeStruct;

        let with_timestamp =
            std::any::TypeId::of::<TimestampOf<C>>() != std::any::TypeId::of::<openraft::impls::NoTimestamp>();
        let len = if with_timestamp { 5 } else { 3 };

        let mut s = serializer.serialize_struct("SnapshotMeta", len)?;
        s.serialize_field("last_log_id", &self.last_log_id)?;
        s.serialize_field("last_membership", &self.last_membership)?;
        s.serialize_field("snapshot_id", &self.snapshot_id)?;
        if with_timestamp {
            s.serialize_field("last_timestamp", &self.last_timestamp)?;
            s.serialize_field("last_membership_timestamp", &self.last_membership_timestamp)?;
        }
        s.end()
    }
}

impl<C> SnapshotMeta<C>
where C: RaftTypeConfig
{
    /// Combine a snapshot's metadata with the id of the transfer it is sent in.
    pub fn new(meta: SnapshotMetaOf<C>, snapshot_id: SnapshotId) -> Self {
        Self {
            last_log_id: meta.last_log_id().cloned(),
            last_membership: meta.stored_membership(),
            snapshot_id,
            last_timestamp: meta.last_timestamp().cloned().unwrap_or_default(),
            last_membership_timestamp: meta.last_membership_timestamp().cloned().unwrap_or_default(),
        }
    }

    /// The snapshot's own metadata, without the transfer id.
    ///
    /// Rejects a non-default membership without a log ID.
    #[since(version = "0.10.3", change = "returns an error for invalid metadata")]
    pub fn into_meta(self) -> Result<SnapshotMetaOf<C>, InstallSnapshotError> {
        let last_log = self.last_log_id.map(|log_id| AtLogPositionOf::<C, ()> {
            log_id,
            payload: (),
            timestamp: self.last_timestamp,
        });
        let last_membership = self
            .last_membership
            .try_into_entry(self.last_membership_timestamp)
            .map_err(|error| InstallSnapshotError::InvalidSnapshotMeta(error.to_string()))?;
        Ok(SnapshotMetaOf::<C>::new(last_log, last_membership))
    }

    /// Get the signature of this snapshot metadata for comparison and identification.
    ///
    /// The transfer id is not part of it: a signature identifies the snapshot, and the id
    /// identifies a transfer session.
    ///
    /// For valid metadata, this matches the signature after [`Self::into_meta()`], without
    /// cloning the membership.
    pub fn signature(&self) -> SnapshotSignatureOf<C> {
        SnapshotSignatureOf::<C> {
            last_log_id: self.last_log_id.clone(),
            last_membership_log_id: self.last_membership.log_id().clone().map(Box::new),
        }
    }
}

impl<C> fmt::Display for SnapshotMeta<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{{snapshot_id: {}, last_log:{}, last_membership: {}",
            self.snapshot_id,
            self.last_log_id.display(),
            self.last_membership
        )?;
        if self.last_timestamp != TimestampOf::<C>::default() {
            write!(f, ", last_timestamp: {}", self.last_timestamp)?;
        }
        if self.last_membership_timestamp != TimestampOf::<C>::default() {
            write!(f, ", last_membership_timestamp: {}", self.last_membership_timestamp)?;
        }
        write!(f, "}}")
    }
}

#[cfg(test)]
mod tests {

    /// The legacy signature equals the core signature of the same metadata, whether each log id
    /// is present or absent, and whatever the transfer id.
    #[test]
    fn test_signature_matches_core_signature() {
        use std::collections::BTreeSet;

        use openraft::Membership;
        use openraft::StoredMembership;
        use openraft::testing::log_id;

        use super::SnapshotMeta;
        use crate::testing::TestConfig;

        let membership = || Membership::new_with_defaults(vec![BTreeSet::from([1, 2])], []);

        let cases = [
            (
                Some(log_id::<TestConfig>(1, 2, 3)),
                StoredMembership::new(Some(log_id::<TestConfig>(4, 5, 6)), membership()),
            ),
            (Some(log_id::<TestConfig>(1, 2, 3)), StoredMembership::default()),
            (None, StoredMembership::default()),
        ];

        for (last_log_id, last_membership) in cases {
            let meta = SnapshotMeta::<TestConfig> {
                last_log_id,
                last_membership,
                snapshot_id: "1-2-3-4".to_string(),
                last_timestamp: Default::default(),
                last_membership_timestamp: Default::default(),
            };

            let core = meta.clone().into_meta().unwrap();
            assert_eq!(meta, SnapshotMeta::new(core.clone(), meta.snapshot_id.clone()));
            let want = core.signature();
            assert_eq!(want.last_log_id, meta.last_log_id);
            assert_eq!(
                want.last_membership_log_id.as_deref(),
                meta.last_membership.log_id().as_ref()
            );

            assert_eq!(want, meta.signature());

            let other_transfer = SnapshotMeta {
                snapshot_id: "5-6-7-8".to_string(),
                ..meta
            };
            assert_eq!(want, other_transfer.signature());
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn test_snapshot_meta_serde() {
        use std::collections::BTreeSet;

        use openraft::Membership;
        use openraft::StoredMembership;
        use openraft::testing::log_id;

        use super::SnapshotMeta;
        use crate::testing::TestConfig;

        let meta = SnapshotMeta::<TestConfig> {
            last_log_id: Some(log_id::<TestConfig>(1, 2, 3)),
            last_membership: StoredMembership::new(
                Some(log_id::<TestConfig>(4, 5, 6)),
                Membership::new_with_defaults(vec![BTreeSet::from([1, 2])], []),
            ),
            snapshot_id: "1-2-3-4".to_string(),
            last_timestamp: Default::default(),
            last_membership_timestamp: Default::default(),
        };

        // The exact 0.9 `SnapshotMeta` layout, with a meaningful `snapshot_id` third field.
        // The field count and order are the compatibility contract with 0.9 peers under
        // positional formats (bincode, postcard), which encode a struct as a bare sequence.
        let want = r#"{"last_log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"last_membership":{"log_id":{"leader_id":{"term":4,"node_id":5},"index":6},"membership":{"configs":[[1,2]],"nodes":{"1":{"addr":"localhost"},"2":{"addr":"localhost"}}}},"snapshot_id":"1-2-3-4"}"#;

        assert_eq!(want, serde_json::to_string(&meta).unwrap());
        assert_eq!(meta, serde_json::from_str::<SnapshotMeta<TestConfig>>(want).unwrap());
    }

    /// With a timestamp type, `last_timestamp` follows `snapshot_id`, and `new()` and
    /// `into_meta()` keep it. A record without it, such as one from 0.9, reads it as the default.
    #[cfg(feature = "serde")]
    #[test]
    fn test_snapshot_meta_serde_with_a_timestamp() {
        use openraft::storage::AtLogPosition;
        use openraft::testing::log_id;
        use openraft::type_config::alias::SnapshotMetaOf;

        use super::SnapshotMeta;

        openraft::declare_raft_types!(TsConfig: Timestamp = u64);

        let core = SnapshotMetaOf::<TsConfig>::new(
            Some(AtLogPosition {
                log_id: log_id::<TsConfig>(1, 2, 3),
                payload: (),
                timestamp: 1_000,
            }),
            Some(AtLogPosition {
                log_id: log_id::<TsConfig>(1, 2, 1),
                payload: Default::default(),
                timestamp: 750,
            }),
        );
        let meta = SnapshotMeta::<TsConfig>::new(core.clone(), "1-2-3-4".to_string());
        assert_eq!(core, meta.clone().into_meta().unwrap(), "new() and into_meta() keep it");

        let json = serde_json::to_string(&meta).unwrap();
        assert!(
            json.ends_with(r#","snapshot_id":"1-2-3-4","last_timestamp":1000,"last_membership_timestamp":750}"#),
            "{json}"
        );
        assert_eq!(meta, serde_json::from_str::<SnapshotMeta<TsConfig>>(&json).unwrap());

        let v09 = json.replace(r#","last_timestamp":1000,"last_membership_timestamp":750"#, "");
        let got = serde_json::from_str::<SnapshotMeta<TsConfig>>(&v09).unwrap();
        assert_eq!(0, got.last_timestamp);
        assert_eq!(0, got.last_membership_timestamp);

        // A config without timestamps skips it, as 0.10.2 did.
        let got = serde_json::from_str::<SnapshotMeta<crate::testing::TestConfig>>(&json).unwrap();
        assert_eq!(
            (&meta.last_log_id, &meta.last_membership, &meta.snapshot_id),
            (&got.last_log_id, &got.last_membership, &got.snapshot_id)
        );
    }
}
