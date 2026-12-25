use std::collections::BTreeMap;
use std::io;

use openraft::alias::AtLogPositionOf;
use prost::Message;

use crate::TypeConfig;
use crate::protobuf as pb;
use crate::typ::Membership;
use crate::typ::SnapshotMeta;

/// In-memory state of the key-value store.
#[openraft::macros::since(version = "0.10.3")]
#[derive(Debug, Default)]
pub struct StateMachineData {
    pub(super) last_applied: Option<AtLogPositionOf<TypeConfig, ()>>,
    pub(super) last_membership: Option<AtLogPositionOf<TypeConfig, Membership>>,
    /// The current value of each key.
    pub data: BTreeMap<String, String>,
}

impl StateMachineData {
    /// Decode a snapshot and verify that its data and metadata cover the same state.
    pub(crate) fn decode_snapshot(data: &[u8], meta: &SnapshotMeta) -> io::Result<Self> {
        let wire = pb::StateMachineData::decode(data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let state = Self::try_from(wire)?;
        if state.last_applied.as_ref() != meta.last_log() {
            let message = format!(
                "snapshot data is applied through {:?}, but its metadata states {:?}",
                state.last_applied.as_ref().map(|position| &position.log_id),
                meta.last_log_id()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        if state.last_membership.as_ref() != meta.last_membership() {
            let message = format!(
                "snapshot data stores membership {:?}, but its metadata states {:?}",
                state.last_membership,
                meta.last_membership()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        Ok(state)
    }
}

impl From<&StateMachineData> for pb::StateMachineData {
    fn from(state: &StateMachineData) -> Self {
        Self {
            last_applied: state.last_applied.as_ref().map(|position| position.log_id.into()),
            data: state.data.clone(),
            last_membership: state.last_membership.as_ref().map(|position| pb::MembershipAtLogPosition {
                log_id: Some(position.log_id.into()),
                membership: Some(position.payload.clone().into()),
            }),
        }
    }
}

impl TryFrom<pb::StateMachineData> for StateMachineData {
    type Error = io::Error;

    fn try_from(wire: pb::StateMachineData) -> io::Result<Self> {
        let last_applied = wire.last_applied.map(|id| AtLogPositionOf::<TypeConfig, ()>::new(id.into(), ()));
        let last_membership = match wire.last_membership {
            None => None,
            Some(position) => {
                let log_id = position
                    .log_id
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "snapshot membership has no log ID"))?;
                let membership = position.membership.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "snapshot membership has no configuration")
                })?;
                let membership =
                    Membership::try_from(membership).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Some(AtLogPositionOf::<TypeConfig, _>::new(log_id.into(), membership))
            }
        };
        Ok(Self {
            last_applied,
            last_membership,
            data: wire.data,
        })
    }
}
