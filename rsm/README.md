# openraft-rsm

Helpers for a replicated state machine (RSM) built on
[Openraft](https://github.com/databendlabs/openraft). A replicated state machine
is the application state that every replica builds by applying the same log
entries, so `RaftStateMachine::apply()` must give the same result on every
replica, and can't read the replica's own clock.

The helpers build on the timestamps that the leader stores in each log entry;
see [entry timestamps](../openraft/src/docs/data/entry-timestamp.md):

- `LogTime` adds durations to a timestamp. `Nanos`, nanoseconds from an origin
  that the timestamp source chooses, implements it.
- `LogClock` keeps a state machine's log time, the greatest timestamp it has
  applied, which every replica computes alike.

The crate is not published yet, and its API may change until it is.
