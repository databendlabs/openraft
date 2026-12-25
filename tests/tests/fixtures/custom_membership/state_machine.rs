use std::io;
use std::sync::Arc;
use std::sync::Mutex;

use futures::Stream;
use futures::TryStreamExt;
use openraft::OptionalSend;
use openraft::RaftSnapshotBuilder;
use openraft::alias::AtLogPositionOf;
use openraft::alias::EntryOf;
use openraft::alias::MembershipOf;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::RaftStateMachine;

use crate::fixtures::custom_membership::test_cluster::TestConfig;

/// A state machine that keeps every entry it applies.
#[derive(Clone, Debug, Default)]
pub struct StateMachine<C>(Arc<Mutex<StateMachineInner<C>>>)
where C: TestConfig;

#[openraft::macros::since(version = "0.10.3", change = "stores the applied watermark in the last log position")]
#[derive(Debug, Default)]
pub struct StateMachineInner<C>
where C: TestConfig
{
    applied: Vec<EntryOf<C>>,
    last_applied: Option<AtLogPositionOf<C, ()>>,
    membership: Option<AtLogPositionOf<C, MembershipOf<C>>>,
}

impl<C> StateMachine<C>
where
    C: TestConfig,
    EntryOf<C>: Clone,
{
    pub(super) fn applied(&self) -> Vec<EntryOf<C>> {
        let inner = self.0.lock().unwrap();
        inner.applied.clone()
    }
}

impl<C> RaftSnapshotBuilder<C> for StateMachine<C>
where C: TestConfig
{
    type SnapshotData = ();

    async fn build_snapshot(&mut self) -> Result<SnapshotOf<C, ()>, io::Error> {
        unimplemented!("the test builds no snapshot")
    }
}

impl<C> RaftStateMachine<C> for StateMachine<C>
where C: TestConfig
{
    type SnapshotData = ();
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<C>, io::Error> {
        let inner = self.0.lock().unwrap();
        Ok(AppliedState {
            last_applied: inner.last_applied.clone(),
            last_membership: inner.membership.clone(),
        })
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<C>, io::Error>> + Unpin + OptionalSend {
        while let Some((entry, responder)) = entries.try_next().await? {
            {
                let mut inner = self.0.lock().unwrap();
                let log_id = entry.log_id();
                let mut timestamp = inner.last_applied.as_ref().map(|last| last.timestamp.clone()).unwrap_or_default();
                if timestamp < entry.timestamp {
                    timestamp = entry.timestamp.clone();
                }
                inner.last_applied = Some(AtLogPositionOf::<C, ()> {
                    log_id: log_id.clone(),
                    payload: (),
                    timestamp,
                });
                if let Some(membership) = entry.get_membership() {
                    inner.membership = Some(AtLogPositionOf::<C, MembershipOf<C>> {
                        log_id,
                        payload: membership,
                        timestamp: entry.timestamp.clone(),
                    });
                }
                inner.applied.push(entry);
            }

            if let Some(responder) = responder {
                responder.send(());
            }
        }

        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(&mut self, _meta: &SnapshotMetaOf<C>, _snapshot: ()) -> Result<(), io::Error> {
        unimplemented!("the test sends no snapshot")
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<C, ()>>, io::Error> {
        Ok(None)
    }
}
