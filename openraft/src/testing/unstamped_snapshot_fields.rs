//! Serde adapters for example and test stores that serialized unstamped positions as separate
//! fields.
//!
//! These preserve the snapshot payload layout while the live state stores `AtLogPosition`.

use openraft_macros::since;

use crate::StoredMembership;
use crate::impls::NoTimestamp;
use crate::log_id::LogId;
use crate::membership::RaftMembership;
use crate::storage::AtLogPosition;
use crate::vote::RaftCommittedLeaderId;

/// Encode an unstamped applied position as an optional log ID.
#[since(version = "0.10.3")]
pub mod log_id {
    use serde::Deserialize;
    use serde::Serialize;

    use super::*;

    /// Serialize only the log ID of the position.
    #[since(version = "0.10.3")]
    pub fn serialize<S, CLID>(value: &Option<AtLogPosition<CLID, ()>>, ser: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
        CLID: RaftCommittedLeaderId,
    {
        value.as_ref().map(|position| &position.log_id).serialize(ser)
    }

    /// Read the log ID back as an unstamped position.
    #[since(version = "0.10.3")]
    pub fn deserialize<'de, D, CLID>(de: D) -> Result<Option<AtLogPosition<CLID, ()>>, D::Error>
    where
        D: serde::Deserializer<'de>,
        CLID: RaftCommittedLeaderId,
    {
        let log_id = Option::<LogId<CLID>>::deserialize(de)?;
        Ok(log_id.map(|log_id| AtLogPosition::new(log_id, ())))
    }
}

/// Encode an unstamped membership position as `StoredMembership`.
#[since(version = "0.10.3")]
pub mod membership {
    use serde::Deserialize;
    use serde::Serialize;
    use serde::de::Error;

    use super::*;

    #[derive(Serialize)]
    #[serde(rename = "StoredMembership", bound = "")]
    struct WireMembership<'a, CLID, Mem>
    where
        CLID: RaftCommittedLeaderId,
        Mem: RaftMembership,
    {
        log_id: Option<&'a LogId<CLID>>,
        membership: &'a Mem,
    }

    /// Serialize the last membership in its old, unstamped layout.
    #[since(version = "0.10.3")]
    pub fn serialize<S, CLID, Mem>(value: &Option<AtLogPosition<CLID, Mem>>, ser: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
        CLID: RaftCommittedLeaderId,
        Mem: RaftMembership,
    {
        let default;
        let (log_id, membership) = match value {
            Some(position) => (Some(&position.log_id), &position.payload),
            None => {
                default = Mem::default();
                (None, &default)
            }
        };
        WireMembership { log_id, membership }.serialize(ser)
    }

    /// Read the last membership, rejecting non-default membership without a log ID.
    #[since(version = "0.10.3")]
    pub fn deserialize<'de, D, CLID, Mem>(de: D) -> Result<Option<AtLogPosition<CLID, Mem>>, D::Error>
    where
        D: serde::Deserializer<'de>,
        CLID: RaftCommittedLeaderId,
        Mem: RaftMembership,
    {
        let stored = StoredMembership::<CLID, Mem>::deserialize(de)?;
        stored.try_into_entry(NoTimestamp).map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use maplit::btreeset;
    use serde::Deserialize;
    use serde::Serialize;

    use super::*;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::impls::Membership;
    use crate::type_config::alias::AtLogPositionOf;
    use crate::type_config::alias::LogIdOf;
    use crate::type_config::alias::MembershipOf;
    use crate::type_config::alias::StoredMembershipOf;

    #[derive(Serialize)]
    struct LegacyFields {
        last_applied: Option<LogIdOf<UTConfig>>,
        membership: StoredMembershipOf<UTConfig>,
        next: u8,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct PositionFields {
        #[serde(default, with = "super::log_id")]
        last_applied: Option<AtLogPositionOf<UTConfig, ()>>,
        #[serde(with = "super::membership")]
        membership: Option<AtLogPositionOf<UTConfig, MembershipOf<UTConfig>>>,
        next: u8,
    }

    #[test]
    fn unstamped_positions_keep_the_legacy_fields() {
        let id = log_id(1, 1, 4);
        let member_id = log_id(1, 1, 2);
        let membership = Membership::new_with_defaults(vec![btreeset! {1, 2}], []);
        let absent = (
            LegacyFields {
                last_applied: None,
                membership: StoredMembership::default(),
                next: 7,
            },
            PositionFields {
                last_applied: None,
                membership: None,
                next: 7,
            },
        );
        let present = (
            LegacyFields {
                last_applied: Some(id),
                membership: StoredMembership::new(Some(member_id), membership.clone()),
                next: 7,
            },
            PositionFields {
                last_applied: Some(AtLogPosition::new(id, ())),
                membership: Some(AtLogPosition::new(member_id, membership)),
                next: 7,
            },
        );
        for (legacy, positions) in [absent, present] {
            let json = serde_json::to_string(&legacy).unwrap();
            assert_eq!(json, serde_json::to_string(&positions).unwrap());
            assert_eq!(positions, serde_json::from_str(&json).unwrap());

            let bytes = bincode::serialize(&legacy).unwrap();
            assert_eq!(bytes, bincode::serialize(&positions).unwrap());
            assert_eq!(positions, bincode::deserialize(&bytes).unwrap());
        }
    }
}
