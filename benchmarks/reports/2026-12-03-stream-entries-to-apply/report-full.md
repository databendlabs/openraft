# Streaming committed entries to `apply()`

## Summary

- #2611 makes the state-machine worker read each apply batch in chunks of up to 1,024 entries
  with `try_get_log_entries()` and pass them to `apply()` as they arrive. Before it, the worker
  read and collected the whole batch first, and read the next batch ahead while `apply()` ran.
- One commit of 65,536 entries: `apply()` starts 0.115 ms after the first log read of its batch
  begins, instead of 2.39 ms after it, once the whole batch was read. The batch is applied 0.95 ms
  sooner, and writes/s rose 15.8% [+11.7%, +22.2%], with a 12 to 14% lower p50 and p99 per
  batch. Peak memory of the process fell from 184 MB to 166 MB, and was lower in all 10 rounds.
- Batches of up to 1,024 entries take one read, as before. On the apply-delay grid and the
  saturated workload, whose batches hold at most 1,024 entries, writes/s and latency changed
  within run-to-run noise in all but two grid rows.
- Those two rows, 256 clients with 500 or 1,000 µs of I/O per `apply()` call, lost 1.6%
  [−3.1%, −0.1%] and 3.3% [−29.4%, −2.2%] of their writes/s. The 1,000 µs row also lost 1.0%
  [−1.3%, −0.1%] in a run before #2611 merged. These runs do not show why.

## What was measured

`benchmarks/minimal/scripts/compare.py` builds both revisions, then runs each workload in
rounds: one round runs main and #2611 back to back on the same host, in an order that rotates
between rounds. For each round it takes the change (#2611 − main) / main; the table gives the
median of those per-round changes, the paired change, with a 95% interval from a bootstrap over
whole rounds. Pairing within a round cancels load swings that slow both builds alike. An interval
that contains 0 means the two builds cannot be told apart.

The revisions are `8e030d93d`, main before #2601 merged the worker's intake and reader, and
`cbaa86a63`, the merge of #2611. The workloads:

- **Apply-delay grid**, `--apply-delays`: 3 members, 256 or 1 clients, with a delay per log read
  of the apply path (`--apply-read-delay-us`, now paid once per chunk), per `apply()` call
  (`--apply-io-delay-us`) and per applied entry (`--apply-entry-delay-us`).
- **Saturated writes**: 1,048,576 writes from 1,024 clients, unpaced, 3 members, 250 µs append
  and flush delays and 500 µs network delay, with `api_batch_capacity` 4,096 and tick,
  heartbeat, election and snapshots off. These are the Makefile's `BENCH_ARGS` with
  `--write-rate 0` and `--operations 1048576`; the commands are in "Reproduce".
- **One commit of 65,536 entries**: one node and one client, which writes 8 batches of 65,536
  entries with `client_write_many()`; `api_batch_capacity` is 65,536, so each batch is one commit
  applied by one `apply()` call. Writes/s counts entries.

`--measure-apply` reports the `apply()` calls and entries per call. Peak RSS is the whole
process, from `/usr/bin/time -l`. Separate runs with the `apply-pipeline` feature record when
each store read and each `apply()` call starts and ends; `results/apply_spans.py` matches each
call with the reads of its range.

## Method

- Machine: Apple M3 Max (16 cores, 128 GiB), macOS 14.5, rustc 1.102.0-nightly (2026-11-19),
  release builds.
- Rounds: 5 for the grid, 10 for the saturated and large-commit runs, 3 and 5 for the
  `apply-pipeline` runs.
- Load: other sessions kept the host busy. The 1-minute load average was 10.9 when the grid
  started and 23 to 28 during the later runs; `compare.py` therefore marks every row as
  diagnostic only. The large-commit rows have tight intervals; in the other workloads a row can
  vary by 20 to 50% from round to round.

## Results

Every row is in [`results/tables.md`](results/tables.md).

### One commit of 65,536 entries

| metric | main | #2611 | change |
| :-- | --: | --: | --: |
| writes/s | 4,160,072 | 4,767,947 | +15.8% [+11.7%, +22.2%] |
| p50 µs per batch | 15,335 | 13,304 | −12.4% [−15.2%, −10.1%] |
| p99 µs per batch | 17,558 | 15,524 | −13.6% [−28.1%, −7.3%] |
| peak RSS | 184.4 MB | 165.9 MB | −10.4%, lower in all 10 rounds |

Per `apply()` call, the median of 40 calls:

| | main | #2611 |
| :-- | --: | --: |
| log reads | 1 | 64 |
| first read starts → `apply()` starts | 2.389 ms | 0.115 ms |
| `apply()` runs | 2.124 ms | 3.306 ms |
| first read starts → `apply()` returns | 4.431 ms | 3.483 ms |

`apply()` runs longer because it now waits for the later chunks of its batch, but the read and
the call overlap, so the batch is applied 0.95 ms sooner. On main the worker held the batch being
applied and the next one read ahead, each collected in full; #2611 holds at most six chunks of
1,024 entries, which is probably most of the 18 MB of peak memory it saves.

### Apply-delay grid, 256 clients

| read µs | I/O µs | entry µs | main writes/s | #2611 writes/s | writes/s change |
| --: | --: | --: | --: | --: | --: |
| 0 | 0 | 0 | 1,404,085 | 1,348,094 | −6.4% [−23.2%, +16.8%] |
| 500 | 0 | 0 | 190,173 | 195,425 | +1.0% [−7.0%, +5.1%] |
| 0 | 500 | 0 | 191,586 | 188,888 | −1.6% [−3.1%, −0.1%] |
| 500 | 500 | 0 | 127,530 | 127,877 | +0.9% [−8.1%, +6.5%] |
| 1,000 | 0 | 0 | 99,217 | 100,580 | +1.7% [−54.4%, +4.3%] |
| 0 | 1,000 | 0 | 97,877 | 95,562 | −3.3% [−29.4%, −2.2%] |
| 0 | 0 | 10 | 77,162 | 78,407 | +1.1% [−11.4%, +3.8%] |
| 0 | 500 | 10 | 56,993 | 56,306 | −1.3% [−1.6%, +0.7%] |

The rows of 1 client changed by −0.8% to +5.9%, every interval containing 0. With 256 clients a
batch holds at most 256 entries, one read in either build, so the read delay costs the same;
before #2611 merged, chunks that started at 64 entries and doubled cost the rows with a read
delay 24 to 41% of their writes/s, which is why the merged code reads fixed chunks of 1,024.

### Saturated writes

Writes/s changed by +0.2% [−19.3%, +9.4%] and p50 by +0.5% [−2.8%, +15.5%]. Both builds made
`apply()` calls of 1,024 entries at p50 and p90, each with one read, and peaked at 512 MB.

## What these numbers do not show

- A store with a real cost per read call, such as a RocksDB seek. A batch of more than 1,024
  entries now pays it once per chunk instead of once per batch.
- Why the two rows with an I/O delay per call lost 1 to 3%. Entries per `apply()` call in those
  rows would show whether #2611 merges fewer batches into one call there.
- Latency on a quiet host: the p99 intervals of the 256-client and saturated rows span up to
  several hundred percent.

## Reproduce

From the repository root, with `BASE=8e030d93d TARGET=cbaa86a63` and
`CFG='{"api_batch_capacity":65536,"enable_tick":false,"enable_heartbeat":false,"enable_elect":false,"snapshot_policy":"Never"}'`:

```sh
python3 benchmarks/minimal/scripts/compare.py --base $BASE --target $TARGET --apply-delays --runs 5
python3 benchmarks/minimal/scripts/compare.py --base $BASE --target $TARGET --runs 10 -- \
  --latency --measure-apply -m 1 -c 1 -b 65536 -n 524288 --raft-config "$CFG"
python3 benchmarks/minimal/scripts/compare.py --base $BASE --target $TARGET --runs 5 \
  --features apply-pipeline -- \
  --latency --measure-apply --measure-apply-pipeline -m 1 -c 1 -b 65536 -n 524288 --raft-config "$CFG"
python3 benchmarks/reports/2026-12-03-stream-entries-to-apply/results/apply_spans.py \
  ~/.cache/openraft-bench/runs/<run-id>
```

The saturated runs, with
`SAT_CFG='{"api_batch_capacity":4096,"enable_tick":false,"enable_heartbeat":false,"enable_elect":false,"snapshot_policy":"Never"}'`:

```sh
SAT='--latency --client-workers 1 --server-workers 16 --clients 1024 --operations 1048576
  --members 3 --batch 1 --warmup-writes 128 --write-rate 0
  --append-delay-us 250 --flush-delay-us 250 --network-delay-us 500'
python3 benchmarks/minimal/scripts/compare.py --base $BASE --target $TARGET --runs 10 -- \
  $SAT --raft-config "$SAT_CFG" --measure-apply
python3 benchmarks/minimal/scripts/compare.py --base $BASE --target $TARGET --runs 3 \
  --features apply-pipeline -- $SAT --raft-config "$SAT_CFG" --measure-apply-pipeline
```
