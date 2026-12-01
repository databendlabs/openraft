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

The second example calls a function once when the current node becomes the leader.
Every metrics update wakes `changed()`, such as a new log entry, a heartbeat, or a membership change,
so a loop that calls the function whenever the state is `Leader` calls it on every update while this node leads.
This loop keeps the leader ID that the previous pass saw this node leading under,
and calls the function only for a leader ID that the previous pass did not show:

```ignore
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::vote::RaftLeaderId;
// Needed where the vote type is generic, such as `C::Vote`.
use openraft::vote::RaftVote;

let mut rx = raft.metrics();

// The leader ID that the previous pass saw this node leading under, if any.
let mut prev_leading = None;
loop {
    let leading = {
        let m = rx.borrow_and_update();
        let leads = m.state == ServerState::Leader
            && m.vote.is_committed()
            && m.vote.leader_id().node_id() == &m.id;
        leads.then(|| m.vote.leader_id().clone())
    };

    if leading.is_some() && leading != prev_leading {
        app_init_leader();
    }
    prev_leading = leading;

    rx.changed().await?;
}
```

The loop follows these rules:

- **Leadership**: the metrics show this node leading when `state` is `Leader`
  and `vote` is committed and names this node.
  `vote` is the vote that storage has flushed, which can lag behind `state`,
  so the loop waits until storage has flushed the committed vote.
- **Initial metrics**: the first pass reads the current metrics without waiting,
  so a node that already leads when the loop starts is initialized at once.
- **Repeated observations**: updates that keep the same leadership,
  such as a new log entry, a heartbeat, or a membership change, call nothing.
  A leader ID includes the term, so leading in a later term calls the function again.
- **Missed transitions**: the receiver keeps only the latest metrics,
  so the loop can miss intermediate transitions:
  a leadership that begins and ends between two reads calls nothing.

[`Raft::on_leader_change()`][] follows the same rules,
and also calls a callback when the leadership ends.

There is also:
- a [`RaftServerMetrics`][] struct that provides only server/cluster related metrics,
  including node id, vote, server state, current leader, etc.,
- and a [`RaftDataMetrics`][] struct that provides only data related metrics,
  such as log, snapshot, etc.

If you are only interested in server metrics, but not data metrics,
subscribe [`RaftServerMetrics`][] with [`Raft::server_metrics()`][] instead.
It changes only when a server field changes,
but a membership change still wakes the loop while this node keeps leading,
so the loop compares leader IDs in the same way:

```ignore
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::vote::RaftLeaderId;
// Needed where the vote type is generic, such as `C::Vote`.
use openraft::vote::RaftVote;

let mut rx = raft.server_metrics();

// The leader ID that the previous pass saw this node leading under, if any.
let mut prev_leading = None;
loop {
    let leading = {
        let m = rx.borrow_and_update();
        let leads = m.state == ServerState::Leader
            && m.vote.is_committed()
            && m.vote.leader_id().node_id() == &m.id;
        leads.then(|| m.vote.leader_id().clone())
    };

    if leading.is_some() && leading != prev_leading {
        app_init_leader();
    }
    prev_leading = leading;

    rx.changed().await?;
}
```

[`RaftMetrics`]: `crate::metrics::RaftMetrics`
[`Raft::metrics()`]: `crate::Raft::metrics`
[`WatchReceiver`]: `crate::async_runtime::WatchReceiver`
[`WatchReceiver::borrow_and_update()`]: `crate::async_runtime::WatchReceiver::borrow_and_update`
[`RaftServerMetrics`]: `crate::metrics::RaftServerMetrics`
[`RaftDataMetrics`]: `crate::metrics::RaftDataMetrics`
[`Raft::server_metrics()`]: `crate::Raft::server_metrics`
[`Raft::on_leader_change()`]: `crate::Raft::on_leader_change`
