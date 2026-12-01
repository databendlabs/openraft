### How to start/stop services when a node becomes leader?

**Problem**: You want to run certain services (e.g., cron jobs, cache warming,
background tasks) only on the leader node, and stop them when the node loses
leadership.

**Solution**: Use [`Raft::on_leader_change()`][] to register callbacks that
are invoked when this node becomes or stops being the leader.

```rust,no_run
use std::sync::Arc;
use std::sync::Mutex;
# use openraft::Raft;
# use openraft::RaftTypeConfig;
# use openraft::storage::RaftStateMachine;
#
# struct CronService;
# impl CronService {
#     async fn shutdown(self) {}
# }
# async fn start_cron_service() -> CronService { CronService }
#
# async fn example<C, SM>(raft: &Raft<C, SM>)
# where
#     C: RaftTypeConfig,
#     SM: RaftStateMachine<C>,
# {

// Each statement below drops its `MutexGuard` before the next `await`:
// a callback's future must be `Send`, and the guard is not.
let service_handle: Arc<Mutex<Option<CronService>>> = Arc::new(Mutex::new(None));
let service_for_start = service_handle.clone();
let service_for_stop = service_handle.clone();

let mut watch_handle = raft.on_leader_change(
    // start: called when this node becomes leader
    move |_leader_id| {
        let service_handle = service_for_start.clone();
        async move {
            // The watch runs one callback at a time, so no other callback
            // fills the slot while the service starts.
            let running = service_handle.lock().unwrap().is_some();
            if !running {
                let service = start_cron_service().await;
                *service_handle.lock().unwrap() = Some(service);
            }
        }
    },
    // stop: called when this node is no longer leader
    move |_old_leader_id| {
        let service_handle = service_for_stop.clone();
        async move {
            let service = service_handle.lock().unwrap().take();
            if let Some(h) = service {
                h.shutdown().await;
            }
        }
    },
);

// Later, when shutting down: `close()` waits for a running callback to
// return, but does not call `stop`, so shut down a service that still runs.
watch_handle.close().await;
let remaining = service_handle.lock().unwrap().take();
if let Some(h) = remaining {
    h.shutdown().await;
}
# }
```

For more fine-grained control over all leader changes in the cluster (not just
this node), use [`Raft::on_cluster_leader_change()`][] instead.

**Important considerations**:

- **Committed leadership**: `start` only fires when the metrics show this node
  running as the leader with a committed vote, acknowledged by a quorum. It does
  not fire while the node is a candidate, or for a committed vote that the node
  keeps after a restart, a removal, or a shutdown.

- **Stop when leadership ends**: `stop` fires once the metrics stop showing
  that leadership: the node follows another leader, campaigns again, steps down
  as a removed leader, or stops. Closing the watch handle ends the callbacks
  without a `stop` call, so stop a service that still runs yourself, as the
  example does after `close()` returns.

- **Alternating callbacks**: The `start` and `stop` callbacks are guaranteed
  to be called in alternating order: `start` → `stop` → `start` → `stop` → ...
  Even if a node transitions directly from leader in Term 1 to leader in Term 2,
  `stop` will be called with the old `leader_id` before `start` is called with
  the new one. This ensures proper resource cleanup between leadership terms.

- **Local observations**: The callbacks follow the local metrics, which keep
  only the latest update, so a short leadership can pass without a callback,
  and a callback runs after the change it reports. A leader cut off from a
  quorum keeps its role, so the services of an old and a new leader can run at
  the same time. Do not use the callbacks to authorize reads or to keep an old
  leader from acting.

- **Idempotent operations**: Ensure your start/stop logic is idempotent.

- **Async callbacks**: The future that a callback returns is awaited before the
  watch reads the metrics again. Unless the `single-threaded` feature is
  enabled, the future must be `Send`, so it cannot hold a
  `std::sync::MutexGuard` across an `await`.

[`Raft::on_leader_change()`]: `crate::Raft::on_leader_change`
[`Raft::on_cluster_leader_change()`]: `crate::Raft::on_cluster_leader_change`
