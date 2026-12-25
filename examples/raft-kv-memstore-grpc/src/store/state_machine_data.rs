use std::collections::BTreeMap;
use std::io;

use openraft::alias::AtLogPositionOf;
use prost::Message;

use crate::TypeConfig;
use crate::protobuf as pb;
use crate::typ::Membership;
use crate::typ::SnapshotMeta;
use crate::typ::StoredMembership;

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
        let membership = state.last_membership.as_ref();
        Self {
            last_applied: state.last_applied.as_ref().map(|position| position.log_id.into()),
            data: state.data.clone(),
            last_membership_log_id: membership.map(|position| position.log_id.into()),
            last_membership: membership.map(|position| position.payload.clone().into()),
        }
    }
}

impl TryFrom<pb::StateMachineData> for StateMachineData {
    type Error = io::Error;

    fn try_from(wire: pb::StateMachineData) -> io::Result<Self> {
        let last_applied = wire.last_applied.map(|id| AtLogPositionOf::<TypeConfig, ()>::new(id.into(), ()));
        let membership = Membership::try_from(wire.last_membership.unwrap_or_default())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let stored = StoredMembership::new(wire.last_membership_log_id.map(Into::into), membership);
        Ok(Self {
            last_applied,
            last_membership: stored.try_into_entry(Default::default())?,
            data: wire.data,
        })
    }
}
