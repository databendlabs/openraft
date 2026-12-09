# Where a write's replication RPC and apply-to-response go

## Summary

- For #2647: the `replication_start`, `rpc_to_follower`, `follower_to_reply` and
  `apply_to_response` hops of the [single-write hops
  report](../2026-12-07-single-write-hops/report-full.md), split into parts on a Linux VM. Three
  `benchmarks/durable` WAL nodes, one paced client, logs on `/dev/shm`, `raft-log`'s flush batch
  wait at 0; three rounds, and three more with every vCPU kept busy. Every write of every traced
  run was split, 6,000 per run.
- **`replication_start` is two wake-ups, not work.** Of its 36 to 43 µs at p50, the log read
  takes 1.4 µs and building the request 1.7 µs. The rest is the leader's own `append()` call,
  16 µs, which RaftCore makes before it publishes the log, and 15 to 16 µs until the replication
  task wakes and reads.
- **The transport is most of the RPC.** reqwest, loopback and hyper take 75 to 82 µs at p50 on
  the way to the follower and 60 to 62 µs back, 21% of a write's mean; a write took 678 to
  706 µs at p50. Encoding and decoding the JSON of the request and the reply take 16 µs at p50
  together.
- **The follower's own path takes 39 µs at p50** besides its flush: 25 µs from
  `Raft::append_entries()` until its RaftCore submits the append, and 14 µs from handling the
  flush until the RPC handler has the answer. The flush itself is the 65 to 67 µs that the [WAL
  append report](../2026-12-07-wal-append-to-persisted/report-full.md) split.
- **`apply_to_response` grows with busy vCPUs in the `/write` handler's wake-up, not in the
  state machine.** The state machine applies the entry and sends its response in 1.3 to 2.0 µs
  at p50 in both sets; the handler then takes 5.7 to 6.5 µs to finish on idle vCPUs and 33 to
  35 µs with every vCPU busy. These runs do not show why.
- The new stamps cost +6 to +34 µs of the client's mean service time, against a 24 µs spread of
  the untraced rounds.

## What was measured

The WAL node now serves and sends Raft RPCs with its own copy of `network-v2-http`'s server and
client, in `benchmarks/durable` (#2676), with the example's routes and JSON wire format. With
`--write-trace` the nodes record, besides the steps of the earlier reports:

| step | where | per |
| :-- | :-- | :-- |
| `request_encode` | the leader's client: encoding the AppendEntries request as JSON | RPC with entries |
| `request_decode` | the follower's server: decoding the request's JSON, after the body arrived | RPC with entries |
| `response_encode` | the follower's server: encoding the reply's JSON, after `Raft::append_entries()` returned | RPC with entries |
| `response_decode` | the leader's client: decoding the reply's JSON, after the body arrived | RPC with entries |
| `replication_read` | each `limited_get_log_entries()` call, through which a replication task reads the entries of its next request | read |
| `responded` | the state machine polling `apply()`'s stream for the next entry; the example's state machine sends an entry's response just before | entry |

Every step also records the Tokio task that recorded it. A replication task reads the log and
sends the RPC that carries what it read, so `write_trace.py` takes, for the RPC of the follower
that answered first, the last read of the same task before the RPC started. The follower's steps
are those inside the span of that RPC. Each hop splits into parts that sum to it:

| hop | part | from | to |
| :-- | :-- | :-- | :-- |
| `replication_start` | `replication_wakeup` | the leader's `append()` call | the replication task's read starts |
| | `replication_read` | the read starts | the read ends |
| | `request_build` | the read ends | the RPC starts |
| `rpc_to_follower` | `request_encode` | the RPC starts | the request's JSON is encoded |
| | `request_transport` | the JSON is encoded | the follower starts decoding it |
| | `request_decode` | the follower starts decoding | the request is decoded |
| | `follower_intake` | the request is decoded | the follower's RaftCore submits its append |
| `follower_to_reply` | `follower_flush` | the follower's append | its RaftCore handles the flush |
| | `follower_answer` | RaftCore handles the flush | the RPC handler starts encoding the reply |
| | `response_encode` | encoding the reply starts | the reply is encoded |
| | `response_transport` | the reply is encoded | the leader starts decoding it |
| | `response_decode` | the leader starts decoding | the RPC call returns |
| `apply_to_response` | `state_machine` | the entry reaches `apply()` | `apply()` asks for the next entry |
| | `response_wakeup` | `apply()` asks for the next entry | the `/write` handler ends |

Each transport part holds the HTTP client or server and the loopback, including receiving the
body. The request's JSON encoding was inside `rpc_to_follower` before too, inside `reqwest`'s
`.json()`; #2647 counted it in `replication_start`.

## Method

- Host: an evot sandbox of the size of the earlier Linux reports' one, Ubuntu 24.04, Linux 6.1,
  a KVM guest with 8 vCPUs (Intel Xeon) and 16 GiB; no `cpuidle` driver, `menu` governor. The 1-minute
  load average was 0.2 to 0.4 during the idle rounds.
- Build: `cde63d9e` (#2676) on `4d7b7aee`, `nightly-2026-11-20`, release, `raft-log` 0.4.8 and
  `chunked-wal` 0.2.5, Python 3.12.3.
- Row: one client, 200 writes/s paced, `--wal-flush-batch-wait-us 0`, logs on `/dev/shm`, 5 s
  warmup, 30 s measured, `--history-every 1`. Three rounds, each a run with `--write-trace` and a
  run without, in that order; then three traced runs, each beside eight `nice -n 19` busy loops,
  one per vCPU, so that no vCPU went idle.

## Results

Ranges over the three runs of each set, µs. Percentiles of parts do not add up to the hop's;
means do. Each run's full output of `write_trace.py` is in [`results/tables.md`](results/tables.md).

| hop or part | p50 | p99 | mean | p50, busy vCPUs | p99, busy vCPUs | mean, busy vCPUs |
| :-- | --: | --: | --: | --: | --: | --: |
| **`replication_start`** | **35.7–43.1** | 117–121 | 43.7–50.0 | **14.3–26.2** | 85.8–91.6 | 24.4–32.4 |
| `replication_wakeup` | 32.0–37.2 | 113–118 | 39.9–45.7 | 12.2–24.2 | 83.6–89.4 | 21.9–29.9 |
| `replication_read` | 1.4 | 4.4–19.8 | 1.9–2.1 | 0.9 | 1.8–1.9 | 1.0–1.1 |
| `request_build` | 1.7–1.8 | 6.6–20.2 | 2.0–2.3 | 1.0–1.1 | 5.0–17.0 | 1.3–1.5 |
| **`rpc_to_follower`** | **110–119** | 307–344 | 122–132 | **49.5–67.2** | 91–113 | 54.3–65.4 |
| `request_encode` | 4.7–4.8 | 17.6–26.1 | 5.0–5.6 | 2.8–2.9 | 6.1–19.7 | 3.2–3.7 |
| `request_transport` | 74.8–82.2 | 254–297 | 84.9–94.2 | 36.2–51.9 | 71.6–89.8 | 40.6–49.3 |
| `request_decode` | 5.5 | 7.6–9.7 | 5.6–5.7 | 2.5–3.0 | 5.7–7.5 | 2.8–3.4 |
| `follower_intake` | 25.1–25.2 | 45.2–57.9 | 26.2–26.6 | 6.5–8.2 | 23.4–29.3 | 7.7–9.0 |
| **`follower_to_reply`** | **145–149** | 559–575 | 166–184 | **60.2–61.5** | 92.0–98.1 | 62.0–63.3 |
| `follower_flush` | 65.4–67.3 | 344–406 | 77.4–90.4 | 19.2–24.3 | 45.0–47.8 | 21.4–26.0 |
| `follower_answer` | 13.2–13.9 | 25.9–38.9 | 13.3–13.6 | 3.6–4.2 | 8.6–20.9 | 4.1–4.9 |
| `response_encode` | 2.0–2.1 | 3.8–4.1 | 2.2 | 0.9–1.0 | 4.3–6.1 | 1.0–1.2 |
| `response_transport` | 60.1–62.1 | 304–337 | 69.2–73.9 | 29.0–31.9 | 51.4–57.0 | 29.3–33.4 |
| `response_decode` | 3.5–3.6 | 8.6–9.4 | 3.8 | 1.7–1.9 | 5.0–5.3 | 2.0 |
| **`apply_to_response`** | **15.3–16.4** | 95–100 | 20.4–21.9 | **34.6–36.9** | 82.6–90.2 | 41.6–44.3 |
| `state_machine` | 1.9–2.0 | 14.0–19.4 | 3.0–3.4 | 1.3–1.5 | 4.7–5.1 | 1.5–1.6 |
| `response_wakeup` | 5.7–6.5 | 93.2–97.9 | 17.0–18.9 | 33.2–35.3 | 80.5–88.2 | 40.1–42.7 |
| **write, total** | **678–706** | 1,420–1,441 | 753–783 | **363–389** | 544–579 | 378–399 |

The other hops, for reference: `client_to_leader` 142 to 151 µs at p50, `leader_intake` 22 to
24, `reply_to_apply` 35 to 36 and `leader_to_client` 137 to 148; 74 to 87, 7 to 8, 14 to 15 and
75 to 85 with busy vCPUs.

### `replication_start`

`replication_wakeup` starts when RaftCore calls the leader's `append()`, and `log-wal`'s
`append()` returns only after it has queued the flush request: 16.4 to 16.5 µs at p50 in these
runs (`submit_to_enqueued` in the tables). RaftCore publishes the submitted log after the call,
at the end of its loop pass. Measured per write, from `append()`'s return until the replication
task's read starts took 14.5 to 16.1 µs at p50 and 23 to 27 µs on the mean; 6.5 to 9.9 and 12
to 16 µs with busy vCPUs. The read through `WalLogStore` and building the request take 3 µs
together.

The [WAL append report](../2026-12-07-wal-append-to-persisted/report-full.md) saw
`replication_start` stay at 33 to 35 µs with busy vCPUs and took it for work. In these runs it
fell to 14 to 26 µs at p50: the wake-up part shrank, and the work it holds, the leader's
`append()` and the 3 µs of read and build, is about half of it.

### The transport and the follower

On the way to the follower, `request_transport` holds reqwest sending the request, the loopback,
hyper reading it and calling the handler, and the handler receiving the body; it is 70 to 72% of
`rpc_to_follower`'s mean. On the way back, `response_transport` holds the same for the reply.
Their p50s add up to 135 to 144 µs; with busy vCPUs, to 65 to 84 µs, so about half of each is
threads waking.

The follower's Openraft parts are `follower_intake`, from the decoded request until its RaftCore
submits the append, and `follower_answer`, from RaftCore handling the flush until the handler has
the answer. Both hold a wake-up, of the follower's RaftCore and of the handler task: with busy
vCPUs they fell from 25 to 7 µs and from 14 to 4 µs at p50.

### `apply_to_response` with busy vCPUs

The earlier report saw this hop grow from 22 to 53 µs at p50 with every vCPU busy, while the
others shrank; here it grew from 15 to 16 µs to 35 to 37 µs. The split puts all of the growth in
`response_wakeup`, from the state machine sending the response until the `/write` handler ends,
which is the handler task waking and returning: 5.7 to 6.5 µs at p50 on idle vCPUs, 33 to 35 µs
with busy ones. `state_machine` did not grow. Why the handler wakes later when every vCPU is busy
is not shown by these runs; the state machine worker and the handler are Tokio tasks of the same
runtime, and the trace does not record which worker thread runs either.

### Overhead

Client service time, mean µs, traced against untraced in each round:

| round | traced | untraced | difference |
| --: | --: | --: | --: |
| 1 | 791 | 757 | +34 |
| 2 | 761 | 754 | +6 |
| 3 | 790 | 778 | +12 |

The untraced rounds spread over 24 µs. The p50 moved by at most one 33 µs histogram bucket.

### Against the earlier runs

The same row in the WAL append report, on a sandbox of the same size two days earlier, took 895 to 958 µs
at p50 per write; these rounds took 678 to 706 µs. Every hop is shorter here, idle and busy
alike, so the VM, or the physical host under it, ran faster; the comparisons in this report are
within these runs.

## What these numbers do not show

- **Which thread runs each task.** The trace records Tokio tasks, not worker threads, so it does
  not show whether a wake-up crossed threads.
- **Concurrent writers.** With more writes per RPC, one transport and one wake-up serve several
  writes.
- **Other transports.** The JSON over HTTP of `network-v2-http` is the benchmark's transport; a
  binary protocol or a streaming one would change both transport parts and the JSON parts.
- **Bare metal or a real disk.** On a disk the follower's flush dominates `follower_to_reply`, as
  the single-write report shows.

## Reproduce

On Linux, from the repository root at #2676 or later:

```sh
P=benchmarks/minimal/scripts
cargo build --release --manifest-path benchmarks/durable/Cargo.toml
B=$PWD/benchmarks/durable/target/release/bench-durable-node
ROW="--clients 1 --read-clients 0 --read-rate 0 --write-rate 200 --seconds 30 --warmup 5 --drain 5 \
  --history-every 1 --history-capacity 20000 --wal-flush-batch-wait-us 0"
for round in 1 2 3; do
  for trace in --write-trace ""; do
    python3 $P/process_profile.py --binary $B $ROW $trace --output /dev/shm/hops-r$round${trace:+-trace}
  done
  python3 $P/write_trace.py /dev/shm/hops-r$round-trace
done

# The same row with every vCPU kept busy, three times.
for round in 1 2 3; do
  for i in $(seq "$(nproc)"); do nice -n 19 sh -c 'while :; do :; done' & done
  python3 $P/process_profile.py --binary $B $ROW --write-trace --output /dev/shm/hops-busy$round
  kill $(jobs -p)
  python3 $P/write_trace.py /dev/shm/hops-busy$round
done
```

`write_trace.py` prints the eight hops, then their parts, then each node's append split.
