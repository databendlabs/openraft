use std::collections::BTreeMap;

use openraft::alias::AtLogPositionOf;
use serde::Deserialize;
use serde::Serialize;

use crate::Membership;
use crate::TypeConfig;
use crate::archive_buffer::ArchiveBuffer;

/// Snapshot contents. Values remain archive handles even in the state machine.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct State {
    pub(crate) last_applied: Option<AtLogPositionOf<TypeConfig, ()>>,
    pub(crate) membership: Option<AtLogPositionOf<TypeConfig, Membership>>,
    pub(crate) values: BTreeMap<String, ArchiveBuffer>,
}
