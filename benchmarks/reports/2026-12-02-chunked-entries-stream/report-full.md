# Default `entries_stream()` in chunks

## Summary

- A consumer of the default `RaftLogReader::entries_stream()` gets its first entry after one
  chunk is read: 1.2 µs for any range of 64 entries or more, against 173 µs for 4,096 entries and
  3.6 ms for 65,536 entries when the whole range was read first.
- A consumer that drops each entry as it arrives holds at most 409,600 bytes of heap, about one
  chunk of 1,024 entries, however long the range. Reading the whole range first held 1.34 MB for
  4,096 entries and 21.5 MB for 65,536.
- Reading and dropping every entry takes 2 to 12% less time for 1 to 4,096 entries, and 21% less
  for 65,536 entries: 2.76 ms instead of 3.49 ms. Probably one chunk stays in the CPU cache while
  the 21 MB of a whole range does not.
- On today's apply path, where the state-machine worker collects the stream, a read is 2 to 12%
  faster. Its peak heap is 10% lower for 4,096 entries (1.47 MB instead of 1.64 MB) and 17% lower
  for 65,536 (21.6 MB instead of 26.2 MB), because the default no longer holds its own `Vec` of
  the whole range next to the worker's.
- The cost is one `try_get_log_entries()` call per chunk, 8 for 4,096 entries and 68 for 65,536,
  each with its own `Vec`. This in-memory store has almost no cost per call; a store with a seek
  or a round trip per call pays it 8 or 68 times instead of once.

## What was measured

`openraft/benches/entries_stream.rs` builds a log of 65,536 normal entries in memory, each with a
256-byte string payload. Its `try_get_log_entries()` clones the entries of the range, as an
in-memory store does. Each read takes 1, 64, 4,096 or 65,536 entries from the middle of the log,
with two readers:

- **whole**: one `try_get_log_entries()` call for the whole range, streamed from a boxed stream,
  as the default did before this change. The bench keeps it as an override.
- **chunked**: the new default, which reads chunks of 64 entries doubling up to 1,024 as the
  stream is polled.

and three consumers:

- **first** takes the first entry and drops the stream: how long a consumer waits to start.
- **consume** drops each entry as it arrives, as a consumer that uses the stream directly does.
- **collect** collects the stream into a `Vec`, as `openraft/src/core/sm/worker/reader.rs` does
  before it calls `apply()`.

Before timing, the bench reads each case once to warm up and once with its counting global
allocator. It prints the Rust heap allocations of that read, counting a reallocation as one, and
how far the allocated bytes rose above their level at the start, including the collected `Vec`.

## Method

- Machine: Apple M3 Max (16 cores, 128 GiB), macOS 14.5, rustc 1.102.0-nightly (2026-11-19),
  release profile, at `35d9ea79f5a1c4f0656233ea29875f1d51a35381` (`ups/main`) with this change.
- criterion 0.8.2 with its defaults: 3 s of warmup and 100 samples over 5 s per case. A read
  completes without waiting, so the bench polls it once with `now_or_never()` and no runtime.
- The bench ran three times in a row. The tables give the median over runs of criterion's
  estimate of the mean time per read. The 1-minute load average was 34 at the start of the first
  run and 3 to 4 at the start of the others.
- For the chunk cap, the bench ran once more with `MAX_CHUNK_ENTRIES` at 256 and once at 4,096,
  for the reads of 4,096 and 65,536 entries.

## Results

Every run is in [`results/tables.md`](results/tables.md).

### Time of one read

Median µs per read.

| consumer | entries | whole | chunked | change |
| :-- | --: | --: | --: | --: |
| first | 1 | 0.053 | 0.047 | −13% |
| first | 64 | 1.24 | 1.20 | −3% |
| first | 4,096 | 173 | 1.20 | −99% |
| first | 65,536 | 3,569 | 1.20 | −100% |
| consume | 1 | 0.057 | 0.050 | −12% |
| consume | 64 | 1.51 | 1.47 | −3% |
| consume | 4,096 | 180 | 177 | −2% |
| consume | 65,536 | 3,494 | 2,762 | −21% |
| collect | 1 | 0.103 | 0.091 | −12% |
| collect | 64 | 1.75 | 1.71 | −2% |
| collect | 4,096 | 217 | 204 | −6% |
| collect | 65,536 | 4,184 | 3,712 | −11% |

A read of 1 or 64 entries is one call either way. It is faster because the stream is no longer
boxed: one heap allocation fewer per read.

### Rust heap use of one read

The counts were the same in every run.

| consumer | entries | whole allocations | chunked allocations | whole peak bytes | chunked peak bytes |
| :-- | --: | --: | --: | --: | --: |
| first | 4,096 | 4,098 | 65 | 1,343,520 | 20,992 |
| first | 65,536 | 65,538 | 65 | 21,495,840 | 20,992 |
| consume | 4,096 | 4,098 | 4,104 | 1,343,520 | 409,600 |
| consume | 65,536 | 65,538 | 65,604 | 21,495,840 | 409,600 |
| collect | 4,096 | 4,109 | 4,115 | 1,638,432 | 1,474,560 |
| collect | 65,536 | 65,553 | 65,619 | 26,214,432 | 21,626,880 |

Each entry costs one allocation, its cloned payload. The chunked reader adds one `Vec` per chunk
and drops the boxed stream: 6 more allocations for 4,096 entries and 66 more for 65,536.

### Chunk cap

µs per read; one run for 256 and 4,096, the median of three for 1,024.

| consumer | entries | cap 256 | cap 1,024 | cap 4,096 |
| :-- | --: | --: | --: | --: |
| consume | 4,096 | 155 | 177 | 173 |
| consume | 65,536 | 2,573 | 2,762 | 3,066 |
| collect | 4,096 | 189 | 204 | 202 |
| collect | 65,536 | 4,029 | 3,712 | 4,104 |

With almost no cost per call, the cap changes the time by about as much as the runs vary: a cap
of 256 read and dropped entries 7 to 12% faster than 1,024 but collected 65,536 entries 9%
slower, and 4,096 was up to 11% slower than 1,024. These are single runs, and the first run of
the three, under load, was up to 25% slower than the others in some cases. A cap of 1,024 makes 4
times fewer calls than 256 on a store whose call costs a seek or a round trip, so this change
keeps 1,024.

## What these numbers do not show

- A store with a cost per call, such as a seek in RocksDB or a network round trip, or with reads
  that wait for I/O. Each chunk pays that cost once.
- The state-machine worker itself: the `collect` consumer stands for its read of one batch.
- Rust heap only: a store that allocates outside Rust is not counted.

## Reproduce

From the repository root:

```sh
cargo bench -p openraft --features bench --bench entries_stream
```

The bench prints the heap table first; criterion then prints the time per read and, for
`consume` and `collect`, the throughput in entries/s.
