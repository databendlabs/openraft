# What the simulated delays of `benchmarks/minimal` take

## Summary

- For #2645: `benchmarks/minimal` now records how long each simulated delay takes, split into
  the hand-off to a blocking-pool thread, the sleep, and the hand-off back, and how long each
  streaming link holds an item. The one-client rows of the [v0.10.0 vs main
  report](../2026-11-17-v0.10.0-vs-main/report-full.md) ran again with it, five rounds each, on a
  Mac and on a Linux VM.
- **Nearly all of a stage's time over its injected delay is the delay's own overshoot.** With
  each delay's actual time subtracted, every single-delay stage keeps −3 to 25 µs, about what
  the same stage takes with no delay at all, 0 to 23 µs. In the `lan` profile, the recorded
  delays on a write's path account for 370 of the 373 µs a write took over its injected delays
  on the Mac.
- **The overshoot comes from the sleep and the hand-offs, and depends on the host.** On the Mac,
  `thread::sleep()` overran by 54 to 64% of the time it was asked for: 13 µs for 20 µs, 104 µs
  for 192 µs; the hand-offs added 11 to 26 µs. On the Linux VM the sleep overran by 61 to 74 µs
  whatever its length, about the 50 µs default timer slack, and the hand-offs added 37 to 58 µs.
- **The network row's +341 µs is two overshoots and a little Openraft.** On the Mac today,
  `persisted → committed` took 351 µs at p50 with a 100 µs delay each way: each direction held
  the entry 164 to 172 µs, 99 µs of delay and 68 µs of overshoot, and 15 µs remained for the
  follower and the commit. The original +341 µs came from runs at a load of 6.6 to 16.1, where
  every overshoot was larger.
- **The link adds no hand-off of its own.** A link holds an item as long as its blocking wait
  takes, so there is nothing to remove. Each write sends two requests and two responses, and the
  second of each waits behind the first one's overshoot; 47 to 50% of the items arrive after
  their deadline. That delays only the commit index a follower learns.

## What was measured

`benchmarks/minimal` simulates each delay with `Delays::wait()`, which runs
`std::thread::sleep(delay)` through `tokio::task::spawn_blocking`, as `blocking_delay()` did. For
every delay of the plain store and network it now records, per kind:

| part | from | to |
| :-- | :-- | :-- |
| `dispatch` | the call | the blocking-pool thread starts the sleep |
| `sleep` | the sleep starts | the sleep returns |
| `resume` | the sleep returns | the calling task runs again |
| `actual` | the call | the calling task runs again |

beside the `requested` delay. Each direction of a streaming link also records, per item, the time
from taking it from its input until yielding it, and whether it reached the far side after its
deadline, which leaves it nothing to wait for. The kinds are `append`, `flush`,
`network_request`, `network_response`, `replication_read`, `apply_read`, `apply_io` and
`apply_entry`; realistic profiles' delays are not recorded. The bench prints one line per kind
after its stage table and adds a `delays` object to its JSON report.

A flush waits for what remains of its delay after the append returns, so its requested time is
190 to 197 µs on the mean for a 200 µs flush delay.

Stage latencies come from the leader's runtime stats over its last 1,024 log ranges; the delays
cover every write since the cluster started, 1,024 warmup writes included. Both are histograms
with buckets 1/16 of their value wide: about 10 µs at 170 µs, so a remainder of a few µs is
within their precision.

## Method

- **Mac:** Apple M1 Max, macOS 13.2.1, the 1-minute load average 1.9 to 2.6 during the runs;
  other applications ran.
- **Linux VM:** an evot sandbox, Ubuntu 24.04, Linux 6.1, a KVM guest with 8 vCPUs (Intel Xeon)
  and 16 GiB, `kvm-clock`, timer slack 50 µs; load 1.2 to 2.1.
- Build: this commit's harness on `4d7b7aee`, `nightly-2026-11-20`, release with the default
  `runtime-stats` feature.
- Rows: `none`, `append` 20 µs, `flush` 200 µs, `network` 100 µs, `apply-read` 50 µs, `apply-io`
  100 µs and `lan` (20 / 200 / 100 / 50 / 100 µs), one client, with the operation counts of the
  original report. Five rounds, each row once per round in that order. Tables give medians over
  the rounds.
- The original rows ran on an Apple M3 Max at `b91ba61d`, before the bench replicated through a
  pipelined `stream_append()` (`7714fb2d`); comparisons with them are of the size of the excess,
  not exact.

## Results

Every round's output is summarized in [`results/tables.md`](results/tables.md).

### One delay at a time

µs; the remainder is the stage's p50 less the p50 of the delays on its path.

| row | stage | no delay | stage p50 | requested | actual p50 | dispatch | sleep over | resume | remainder |
| :-- | :-- | --: | --: | --: | --: | --: | --: | --: | --: |
| Mac, append | submitted → persisted | 0 | 38 | 20 | 41 | 4.3 | 12.7 | 7.3 | −3 |
| Mac, flush | submitted → persisted | 0 | 352 | 192 | 328 | 15.8 | 104.4 | 9.8 | 24 |
| Mac, network | persisted → committed | 12 | 351 | 2 × 99 | 164 + 172 | 7.4, 7.9 | 54.8, 54.6 | 6.3, 5.9 | 15 |
| Mac, apply read | committed → applied | 6 | 102 | 50 | 94 | 7.4 | 29.4 | 6.3 | 8 |
| Mac, apply I/O | committed → applied | 6 | 176 | 100 | 172 | 7.4 | 54.8 | 6.4 | 4 |
| VM, append | submitted → persisted | 1 | 121 | 20 | 119 | 15.2 | 61.5 | 22.1 | 2 |
| VM, flush | submitted → persisted | 1 | 349 | 190 | 328 | 29.7 | 73.8 | 27.8 | 21 |
| VM, network | persisted → committed | 23 | 421 | 2 × 98 | 205 + 213 | 22.7, 19.8 | 65.2, 65.1 | 25.8, 26.5 | 3 |
| VM, apply read | committed → applied | 17 | 178 | 50 | 156 | 20.6 | 60.7 | 20.5 | 22 |
| VM, apply I/O | committed → applied | 17 | 230 | 100 | 205 | 19.7 | 62.1 | 22.8 | 25 |

Dispatch, sleep overshoot and resume are means. For the network row, the two values are the
request and the response directions, and the actual p50 is each link's time from taking the
entry's request or response until yielding it.

On both hosts the remainder is about what the stage takes with no delay. The stage with a delay
holds the delay, its overshoot and the Openraft work it held before; the delay added no
Openraft work.

### The network row

The issue's +341 µs was the original run's `persisted → committed`, 541 µs, less its two 100 µs
delays. Today on the Mac the same stage took 351 µs at p50:

- the request link held the entry's request 164 µs at p50: 99 µs requested, and 68 µs of
  overshoot on the mean, of which 7 µs dispatch, 55 µs sleep and 6 µs resume;
- the response link held the response 172 µs, with the same split;
- 15 µs remained: the follower's `stream_append()` intake and its append, which has no delay in
  this row, and the leader handling the response and committing; with no delays, this stage
  takes 12 µs.

The original issue saw the network cost about 170 µs over each 100 µs delay, twice the flush's
overshoot. Today each direction costs 68 µs over its delay on the Mac and the flush 130 µs: the
network is not costlier per delay. The original runs ran at a 1-minute load of 6.6 to 16.1,
where each sleep and hand-off ran later.

The link's producer task takes each item, stamps its deadline and sends it on a channel to the
consumer, which waits for what remains of the delay. An item's time from being taken to being
yielded matches the blocking wait's actual time, so the producer and the channel add nothing to
remove. Each write sends two AppendEntries requests, one with the entry and one with the new
commit index, and two responses. The consumer waits for one item at a time, so the second item
of each pair is still queued when the first one's overshoot ends, after its own deadline: 47 to
50% of the items in the one-client network row are late and wait for nothing. Only the
follower's knowledge of the commit index waits for them.

### All delays: `lan`

| host | proposed → applied p50 | requested on the path | delays on the path, actual | none, proposed → applied |
| :-- | --: | --: | --: | --: |
| Mac | 963 | 590 | 960 | 24 |
| VM | 1,412 | 590 | 1,359 | 48 |

The path is the leader's append, the request, the follower's append and flush, the response, and
the apply read and I/O; the leader's own flush runs while the request travels. The actual times
are the delays' means: on the Mac 41 + 163 + 41 + 302 + 159 + 89 + 164 µs. A write took 373 µs
more than its requested delays on the Mac, of which the delays' overshoot is 370 µs; on the VM,
822 µs more, of which 769 µs. What is left, 3 and 53 µs, is within the precision of comparing a
p50 with means, and about what a write takes with no delays.

Stage by stage on the Mac, `submitted → persisted` took 343 µs at p50, against 41 + 302 µs of
append and flush; `committed → applied` took 281 µs, against 89 + 164 µs of apply read and I/O,
which leaves 28 µs where the `none` row takes 6 µs.

## What it means for the in-process reports

A stage that holds a delay holds its overshoot too, and the overshoot is not Openraft's: it is
24 to 131 µs per delay here, and varies with the host and its load. The in-process reports with
delays, such as the v0.10.0 comparison, compared builds on the same delays, so their comparisons
stand; their absolute stage times over the injected delays belong to the harness. A report that
attributes a stage's time should subtract the recorded `delays`, as the tables above do.

## What these numbers do not show

- **Many clients.** With 256 clients many delays overlap, and the blocking pool's threads and the
  Tokio workers compete; these rows have one client.
- **Exact delays.** The harness still sleeps; it records the overshoot instead of removing it.
- **Realistic profiles.** Their delays go through the old `blocking_delay()` and are not
  recorded.
- **A quiet Mac.** Other applications ran on the Mac.

## Reproduce

From the repository root:

```sh
cargo build --release --manifest-path benchmarks/minimal/Cargo.toml --bin bench
B=benchmarks/minimal/target/release/bench
for round in 1 2 3 4 5; do
  $B --latency -c 1 -n 49917
  $B --latency -c 1 -n 12769 --append-delay-us 20
  $B --latency -c 1 -n 4776  --flush-delay-us 200
  $B --latency -c 1 -n 2000  --network-delay-us 100
  $B --latency -c 1 -n 12525 --apply-read-delay-us 50
  $B --latency -c 1 -n 8041  --apply-io-delay-us 100
  $B --latency -c 1 -n 2000  --append-delay-us 20 --flush-delay-us 200 --network-delay-us 100 \
    --apply-read-delay-us 50 --apply-io-delay-us 100
done
```

Each run prints the stage table and one line per kind of delay on stderr, and its JSON report,
with `delays`, as the last line of stdout.
