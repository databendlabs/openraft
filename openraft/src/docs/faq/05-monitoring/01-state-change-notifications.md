### How to get notified when the server state changes?

To monitor the state of a Raft node,
it's recommended to subscribe to updates in the [`RaftMetrics`][]
by calling [`Raft::metrics()`][].
It returns a watch receiver of the runtime;
import the [`WatchReceiver`][] trait to call its methods.

[`WatchReceiver::borrow_and_update()`][] returns the latest metrics and marks them as seen,
so that the following `changed()` waits for a newer value.
Its guard can hold a read lock that blocks Raft from publishing new metrics:
copy or clone the needed fields into locals,
so that the guard is released before calling application code or `.await`.

The following code snippet provides an example of how to wait for changes in `RaftMetrics` until a leader is elected:

```ignore
use openraft::async_runtime::WatchReceiver;

let mut rx = raft.metrics();
loop {
    let current_leader = rx.borrow_and_update().current_leader.clone();
    if let Some(l) = current_leader {
        return Ok(Some(l));
    }

    rx.changed().await?;
}
```

To run code when this node becomes the leader and when it stops, use
[`Raft::on_leader_change()`][]; see
[How to start/stop services when a node becomes leader?](#how-to-startstop-services-when-a-node-becomes-leader)

[`Raft::server_metrics()`][] publishes [`RaftServerMetrics`][] for fields such as the server state,
flushed vote, and membership.
[`Raft::data_metrics()`][] publishes [`RaftDataMetrics`][] for fields such as the log and snapshot.

[`RaftMetrics`]: `crate::metrics::RaftMetrics`
[`Raft::metrics()`]: `crate::Raft::metrics`
[`WatchReceiver`]: `crate::async_runtime::WatchReceiver`
[`WatchReceiver::borrow_and_update()`]: `crate::async_runtime::WatchReceiver::borrow_and_update`
[`RaftServerMetrics`]: `crate::metrics::RaftServerMetrics`
[`RaftDataMetrics`]: `crate::metrics::RaftDataMetrics`
[`Raft::data_metrics()`]: `crate::Raft::data_metrics`
[`Raft::server_metrics()`]: `crate::Raft::server_metrics`
[`Raft::on_leader_change()`]: `crate::Raft::on_leader_change`
