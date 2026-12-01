### How to synchronize snapshots from leader to followers without rebuilding?

By default, each node builds its own snapshots independently. If you want the leader to build
a snapshot once and distribute it to followers (to save CPU/memory), you can implement this
using [`Raft::with_state_machine`][] and custom state machine methods.

**Why this isn't part of the core protocol:**

The Raft protocol only sends snapshots when a follower is missing logs (after log compaction).
In this case, the snapshot is always newer than the follower's state, so there's no need to
"save without installing". The edge case of receiving an old snapshot (e.g., delayed network
message) should simply be ignored.

**Key insight: Your state machine, your methods**

The [`RaftStateMachine`][] trait defines the minimum interface Openraft needs. Your
implementation can (and should) include additional methods for application-specific operations.

**Implementation approach:**

1. **Add custom methods to your state machine:**

```rust,ignore
use std::io;
use openraft::storage::RaftStateMachine;

pub struct MyStateMachine {
    // Your data
}

impl MyStateMachine {
    /// Custom method: force save snapshot without version checks
    /// This is YOUR method, not part of the RaftStateMachine trait
    pub async fn force_save_snapshot(&mut self, data: Vec<u8>) -> Result<(), io::Error> {
        // Your custom save logic - you control the rules
        self.snapshot_store.write(&data).await
    }
}

impl RaftStateMachine<TypeConfig> for MyStateMachine {
    // Standard trait methods...
}
```

2. **Use [`Raft::with_state_machine`][] to call your custom methods:**

```rust,ignore
// On follower: receive and save snapshot from leader
let snapshot_data = receive_snapshot_from_leader().await?;

raft.with_state_machine(|sm: &mut MyStateMachine| {
    Box::pin(async move {
        // Call YOUR custom method
        sm.force_save_snapshot(snapshot_data).await
    })
}).await??;
```

**Example: Custom snapshot distribution:**

[`Trigger::snapshot`][] returns `Ok(())` once the build request is queued. It does not wait for
the build or return the snapshot. The leader below requests a build, waits with a deadline until
[`RaftMetrics::snapshot`][] shows a snapshot that includes the entries it has applied, then
fetches that snapshot with [`Raft::get_snapshot`][] and checks it before sending it:

```rust,no_run
use std::error::Error;
use std::time::Duration;
use openraft::Raft;
use openraft::async_runtime::WatchReceiver;
use openraft::metrics::Metric;
# use std::io;
# use std::io::Cursor;
# use futures_util::Stream;
# use openraft::OptionalSend;
# use openraft::RaftSnapshotBuilder;
# use openraft::storage::EntryResponder;
# use openraft::storage::RaftStateMachine;
# use openraft::type_config::alias::LogIdOf;
# use openraft::type_config::alias::SnapshotMetaOf;
# use openraft::type_config::alias::SnapshotOf;
# use openraft::type_config::alias::StoredMembershipOf;
#
# openraft::declare_raft_types!(TypeConfig);
#
# type NodeId = u64;
#
# pub struct MyStateMachine;
#
# impl MyStateMachine {
#     pub async fn force_save_snapshot(&mut self, _data: Vec<u8>) -> Result<(), io::Error> {
#         unimplemented!()
#     }
# }
#
# impl RaftStateMachine<TypeConfig> for MyStateMachine {
#     type SnapshotData = Cursor<Vec<u8>>;
#     type SnapshotBuilder = MySnapshotBuilder;
#
#     async fn applied_state(
#         &mut self,
#     ) -> Result<(Option<LogIdOf<TypeConfig>>, StoredMembershipOf<TypeConfig>), io::Error> {
#         unimplemented!()
#     }
#
#     async fn apply<Strm>(&mut self, _entries: Strm) -> Result<(), io::Error>
#     where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
#         unimplemented!()
#     }
#
#     async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
#         unimplemented!()
#     }
#
#     async fn install_snapshot(
#         &mut self,
#         _meta: &SnapshotMetaOf<TypeConfig>,
#         _snapshot: Self::SnapshotData,
#     ) -> Result<(), io::Error> {
#         unimplemented!()
#     }
#
#     async fn get_current_snapshot(
#         &mut self,
#     ) -> Result<Option<SnapshotOf<TypeConfig, Self::SnapshotData>>, io::Error> {
#         unimplemented!()
#     }
# }
#
# pub struct MySnapshotBuilder;
#
# impl RaftSnapshotBuilder<TypeConfig> for MySnapshotBuilder {
#     type SnapshotData = Cursor<Vec<u8>>;
#
#     async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, Self::SnapshotData>, io::Error> {
#         unimplemented!()
#     }
# }
#
# async fn read_snapshot_file(
#     _snapshot: &SnapshotOf<TypeConfig, Cursor<Vec<u8>>>,
# ) -> Result<Vec<u8>, io::Error> {
#     unimplemented!()
# }
#
# async fn send_snapshot_rpc(_target: NodeId, _data: Vec<u8>) -> Result<(), io::Error> {
#     unimplemented!()
# }

// Leader builds and distributes snapshot
async fn distribute_snapshot(
    leader: &Raft<TypeConfig, MyStateMachine>,
    followers: Vec<NodeId>,
) -> Result<(), Box<dyn Error>> {
    // The snapshot must include every entry this leader has applied so far.
    let required = leader.metrics().borrow_watched().last_applied.clone();

    // Request a build. `Ok(())` means only that the request is queued.
    leader.trigger().snapshot().await?;

    // Wait until this node has a snapshot that includes `required`.
    leader
        .wait(Some(Duration::from_secs(60)))
        .ge(Metric::Snapshot(required.clone()), "snapshot includes the applied entries")
        .await?;

    // `get_snapshot()` returns what the state machine's `get_current_snapshot()`
    // returns, so check that it still includes `required` before sending it.
    let Some(snapshot) = leader.get_snapshot().await? else {
        return Err("the state machine returned no snapshot".into());
    };
    if snapshot.meta.last_log_id < required {
        let msg = format!("snapshot ends at {:?}, before {:?}", snapshot.meta.last_log_id, required);
        return Err(msg.into());
    }

    // Send to followers via custom RPC
    for follower_id in followers {
        let snapshot_data = read_snapshot_file(&snapshot).await?;
        send_snapshot_rpc(follower_id, snapshot_data).await?;
    }
    Ok(())
}

// Follower receives and saves snapshot
async fn receive_snapshot(
    follower: &Raft<TypeConfig, MyStateMachine>,
    snapshot_data: Vec<u8>,
) -> Result<(), Box<dyn Error>> {
    follower.with_state_machine(|sm: &mut MyStateMachine| {
        Box::pin(async move {
            sm.force_save_snapshot(snapshot_data).await
        })
    }).await??;
    Ok(())
}
```

The wait times out when no snapshot that includes `required` is built in time. The build can be
slow, or the request can start no build at all. If a build is outstanding when RaftCore handles
the request, no second build starts, and the snapshot of the outstanding build may not include
`required`. The state machine can also decline the request by returning `None` from
[`RaftStateMachine::try_create_snapshot_builder`][], which Openraft calls with `force = false`.
To retry, call `distribute_snapshot()` again, which sends a new request.

**Note:** This optimization is application-specific. The core Raft protocol handles snapshot
transfer automatically when needed for log replication.

[`Raft::with_state_machine`]: `crate::Raft::with_state_machine`
[`RaftStateMachine`]: `crate::storage::RaftStateMachine`
[`Trigger::snapshot`]: `crate::raft::trigger::Trigger::snapshot`
[`RaftMetrics::snapshot`]: `crate::RaftMetrics::snapshot`
[`Raft::get_snapshot`]: `crate::Raft::get_snapshot`
[`RaftStateMachine::try_create_snapshot_builder`]: `crate::storage::RaftStateMachine::try_create_snapshot_builder`
