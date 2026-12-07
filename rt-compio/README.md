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

No measurement here shows what SQPOLL saves yet;
[#2654](https://github.com/databendlabs/openraft/issues/2654) tracks it.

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

On an 8-vCPU KVM guest, a 50 µs window gave a 3-node cluster on Compio, one runtime thread per
node, 3.0 times the writes per second with one client and 1.7 times with 16. That cluster had no
network or disk delay, so its writes were mostly thread wake-ups: this is a best case, and a
reply or an `fsync` that takes longer than the window leaves less to save. It cost about one
more core while writes flowed, and 0.15% more of a core on the leader of an idle cluster. See
[the report](reports/2026-12-07-idle-spin/report-full.md).
