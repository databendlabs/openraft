# Engine and Runtime Architecture

Openraft separates consensus logic (**Engine**) from I/O execution (**Runtime**).

## Architecture

The **Engine** (`engine/mod.rs`) contains the Raft algorithm as a pure state machine:
- Receives events (writes, votes, timeouts)
- Updates internal state
- Outputs `Command` instructions (`engine/command.rs`)

The **Runtime** (`runtime/mod.rs`) handles I/O:
- Executes commands via `RaftRuntime::run_command()`
- Interacts with storage and network
- Reports completion back to Engine as new events

This event-driven loop enables testing Engine logic without I/O dependencies.

## Write Operation Flow

This diagram shows how a client write request flows through the system:

```text
Client                    Engine                         Runtime      Storage      Network
  |                         |      write x=1                |            |            |
  |-------------------------------------------------------->|            |            |
  |        event:write      |                               |            |            |
  |        .------------------------------------------------|            |            |
  |        '--------------->|                               |            |            |
  |                         |      cmd:append-log-1         |            |            |
  |                         |--+--------------------------->|   append   |            |
  |                         |  |                            |----------->|            |
  |                         |  |                            |<-----------|            |
  |                         |  |   cmd:replicate-log-1      |   ok       |            |
  |                         |  '--------------------------->|            |            |
  |                         |                               |            |   send     |
  |                         |                               |------------------------>|
  |                         |                               |            |   send     |
  |                         |                               |------------------------>|
  |                         |                               |            |            |
  |                         |                               |<------------------------|
  |         event:ok        |                               |   ok       |            |
  |        .------------------------------------------------|            |            |
  |        '--------------->|                               |            |            |
  |                         |                               |<------------------------|
  |         event:ok        |                               |   ok       |            |
  |        .------------------------------------------------|            |            |
  |        '--------------->|                               |            |            |
  |                         |   cmd:commit-and-apply-log-1  |            |            |
  |                         |------------------------------>|            |            |
  |                         |                               |   save     |            |
  |                         |                               |   committed|            |
  |                         |                               |----------->|            |
  |                         |                               |<-----------|            |
  |                         |                               |   ok       |            |
  |                         |                               |   apply    |            |
  |                         |                               |----------->|            |
  |                         |                               |<-----------|            |
  |                         |                               |   ok       |            |
  |<--------------------------------------------------------|            |            |
  |        response         |                               |            |            |
```

## Flow Breakdown

1. **Write Request**: Client → Runtime → Engine receives write event

2. **Log Append**: Engine outputs `AppendEntries` command → Runtime persists to Storage

3. **Replication**: Engine outputs `Replicate` commands → Runtime sends to followers via Network

4. **Acknowledgment**: Followers respond → Runtime reports completion events to Engine

5. **Commit**: Engine determines quorum → Outputs one `SaveCommittedAndApply` command → Runtime
   saves the committed log id to Storage, then sends an `Apply` command to the state machine worker

6. **Apply**: State machine worker passes the committed entries to `RaftStateMachine::apply()`,
   which sends each entry's result to its Client

## Benefits

**Testability**: Engine tests run without I/O - verify consensus logic with pure state transitions

**Clarity**: Raft algorithm isolated from storage/network implementation details

**Flexibility**: Swap Runtime implementations without touching consensus logic

## Command Types

Key command categories (see `Command` enum in `engine/command.rs`):

- **Storage**: `AppendEntries`, `TruncateLog`, `PurgeLog`
- **Commit and Apply**: `SaveCommittedAndApply` saves the committed log id to the log store, then
  sends the newly committed entries to the state machine worker to apply
- **State Machine**: `StateMachine` forwards a state machine worker command
- **Network**: `Replicate`, `ReplicateCommitted`, `BroadcastHeartbeat`, `SendVote`
- **Membership**: `RebuildReplicationStreams`

Each command is executed by Runtime and may trigger new events back to Engine.

The state machine worker runs its own commands, the `sm::Command` enum in `core/sm/command.rs`,
such as `Apply`, `BuildSnapshot`, and `InstallFullSnapshot`. These are not engine commands. The
Runtime creates `Apply` itself when it runs `SaveCommittedAndApply`, and the engine wraps
`BuildSnapshot` and `InstallFullSnapshot` in a `StateMachine` command.
