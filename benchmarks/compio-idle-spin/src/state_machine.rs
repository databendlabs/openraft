//! A state machine that records only what it applied, so a write costs no application work.

use std::cell::RefCell;
use std::io;
use std::io::Cursor;
use std::rc::Rc;

use futures::Stream;
use futures::TryStreamExt;
use openraft::OptionalSend;
use openraft::RaftSnapshotBuilder;
use openraft::alias::AtLogPositionOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::RaftStateMachine;

use crate::type_config::EntryPayload;
use crate::type_config::LogId;
use crate::type_config::Snapshot;
use crate::type_config::SnapshotData;
use crate::type_config::SnapshotMeta;
use crate::type_config::StoredMembership;
use crate::type_config::TypeConfig;

/// The state machine of one node: the last applied log id and the membership.
#[derive(Debug, Default)]
pub struct StateMachine {
    last_applied: RefCell<Option<LogId>>,
    membership: RefCell<StoredMembership>,
}

impl RaftSnapshotBuilder<TypeConfig> for Rc<StateMachine> {
    type SnapshotData = SnapshotData;

    async fn build_snapshot(&mut self) -> Result<Snapshot, io::Error> {
        Ok(Snapshot {
            meta: SnapshotMeta {
                last_log_id: *self.last_applied.borrow(),
                last_membership: self.membership.borrow().clone(),
                last_timestamp: Default::default(),
            },
            snapshot: Cursor::new(Vec::new()),
        })
    }
}

impl RaftStateMachine<TypeConfig> for Rc<StateMachine> {
    type SnapshotData = SnapshotData;
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
        let last_applied = self.last_applied.borrow().map(|log_id| AtLogPositionOf::<TypeConfig, ()>::new(log_id, ()));
        let last_membership = self.membership.borrow().clone().try_into_entry(Default::default())?;
        Ok(AppliedState {
            last_applied,
            last_membership,
        })
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        while let Some((entry, responder)) = entries.try_next().await? {
            *self.last_applied.borrow_mut() = Some(entry.log_id);
            let value = match entry.payload {
                EntryPayload::Blank => 0,
                EntryPayload::Normal(value) => value,
                EntryPayload::Membership(membership) => {
                    *self.membership.borrow_mut() = StoredMembership::new(Some(entry.log_id), membership);
                    0
                }
            };
            if let Some(responder) = responder {
                responder.send(value);
            }
        }
        Ok(())
    }

    async fn install_snapshot(&mut self, meta: &SnapshotMeta, _snapshot: SnapshotData) -> Result<(), io::Error> {
        *self.last_applied.borrow_mut() = meta.last_log_id;
        *self.membership.borrow_mut() = meta.last_membership.clone();
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot>, io::Error> {
        Ok(None)
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}
