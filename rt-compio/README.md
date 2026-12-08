# openraft-rt-compio

compio [`AsyncRuntime`][rt_link] support for Openraft.

[rt_link]: https://docs.rs/openraft/latest/openraft/async_runtime/trait.AsyncRuntime.html

## Configuring the Compio runtime

`CompioRuntime::new()` builds its Compio runtime with Compio's defaults. To set something else,
such as the CPUs the thread may run on or io_uring's submission-queue polling thread (SQPOLL),
build the runtime with Compio's `RuntimeBuilder` and pass it to `CompioRuntime::from_runtime()`:

```rust,ignore
use std::time::Duration;

use openraft_rt_compio::CompioRuntime;
use openraft_rt_compio::compio::driver::ProactorBuilder;
use openraft_rt_compio::compio::runtime::RuntimeBuilder;

let mut proactor = ProactorBuilder::new();
proactor.sqpoll_idle(Duration::from_millis(10));
let rt = RuntimeBuilder::new().with_proactor(proactor).build()?;
let rt = CompioRuntime::from_runtime(rt);
```

SQPOLL saves the system call of each submission, and its thread runs a core while the runtime
submits more often than its idle time; see [a low-latency setup](#a-low-latency-setup).

## Spinning before blocking

When no task is ready, Compio blocks the thread in the kernel until an event or a timer arrives,
and waking it again can cost tens of µs, more on a VM. `CompioRuntime::with_idle_spin(window)`
keeps the thread polling for `window` after a task last ran, so a hand-off that arrives within the
window needs no wake-up:

```rust,ignore
use std::time::Duration;

use openraft_rt::AsyncRuntime;
use openraft_rt_compio::CompioRuntime;

let mut rt = CompioRuntime::new(1).with_idle_spin(Duration::from_micros(50));
rt.block_on(async {
    // Start Raft and serve requests here.
});
```

Due timers still fire while the thread polls. Spinning keeps a core busy for up to `window` after
every burst of work, so it suits a thread that owns its core; it is off by default. It applies only
while `CompioRuntime::block_on` runs, not to a runtime started with `#[compio::main]`.

On an 8-vCPU KVM guest, a 3-node cluster on Compio, one runtime thread per node, with an
in-memory log and in-process channels that stream replication to the follower's
`Raft::stream_append()`:

- With no network delay, a 50 µs window gave one client 2.0 times the writes per second, p50
  23.5 µs instead of 58.5 µs, and 16 clients 1.4 times. It cost about one more core while writes
  flowed, and 0.12% more of a core on the leader of an idle cluster.
- With a simulated one-way delay of 20 µs, a 100 µs window gave one client 1.29 times the writes;
  at 100 µs, 13% more and a 43% lower p99; at 500 µs, nothing. It cost 2.9 to 5.3 times the CPU
  per write. A window helps only when it outlasts the wait between a write's messages, such as a
  round trip.

These are best cases: nothing is synced to disk, and the delay is the same for every message. See
[the report](reports/2026-12-08-idle-spin-streaming/report-full.md). Earlier reports, whose
cluster used the default `stream_append()` with one request in flight, are
[without delay](reports/2026-12-07-idle-spin/report-full.md) and
[with delay](reports/2026-12-07-idle-spin-with-network-delay/report-full.md).

## A low-latency setup

For the lowest latency of a write, on threads that own their cores and a network whose round
trip is shorter than about 50 µs, combine a 50 µs window with SQPOLL:

```rust,ignore
use std::time::Duration;

use openraft_rt::AsyncRuntime;
use openraft_rt_compio::CompioRuntime;
use openraft_rt_compio::compio::driver::ProactorBuilder;
use openraft_rt_compio::compio::runtime::RuntimeBuilder;

let mut proactor = ProactorBuilder::new();
proactor.sqpoll_idle(Duration::from_millis(10));
let rt = RuntimeBuilder::new().with_proactor(proactor).build()?;

let mut rt = CompioRuntime::from_runtime(rt).with_idle_spin(Duration::from_micros(50));
rt.block_on(async {
    // Start Raft and serve requests here.
});
```

In the cluster above with no delay, this gave one client 41,683 writes per second at a p50 of
22.9 µs, against 25,432 at 33.3 µs with the window alone and 13,919 at 68.0 µs with neither, and
16 clients 22% more than the window alone. It cost about 6 of the VM's 8 vCPUs for one client:
each node's thread ran about a core, and each runtime's SQPOLL thread ran a whole core all the
time. SQPOLL did not make a blocked runtime wake sooner; it made the sender's wake-up cheaper,
1.6–2.5 µs instead of 8.2–10.5 µs. Without a window, or at a 20 µs delay, it gave between −7%
and +42%. With round trips of 200 µs or more, leave the window off: it then costs 3 to 5 times
the CPU per write for a lower p99 at best.
