# log-rocks `entries_stream()`

## Summary

- `RocksLogStore::entries_stream()` reads entries 17 to 28% faster than the default
  implementation on `main`. A read of 4,096 entries takes 1.07 ms instead of 1.48 ms when each
  entry is dropped as it arrives, 3.8 instead of 2.8 million entries/s. It takes 1.24 ms instead
  of 1.54 ms when the entries are collected into a `Vec`, as the state-machine worker does.
- A read makes one Rust heap allocation per entry instead of three: 4,098 instead of 12,303 for
  4,096 entries. The one left is the entry's payload string.
- A consumer that drops each entry as it arrives holds 264 bytes of heap at most, whatever the
  range length. On `main`, a read of 4,096 entries grew the heap by 1.34 MB. The state-machine
  worker collects the entries, so on the apply path the peak falls only from 1.64 MB to
  1.34 MB, the collected `Vec` itself.
- Most of the time saved comes from the new range reader, which `try_get_log_entries()` also
  uses: the default `entries_stream()` over it reads 4,096 entries 17 to 18% faster than on
  `main`. Streaming without the intermediate `Vec` saves another 13% for a consumer that drops
  entries, and 2% for one that collects them.
- Decoding the JSON of an entry takes about 220 ns of the 261 ns that a streamed entry now
  costs. Going faster needs another value encoding, which would change the stored format.

## What was measured

`benches/entries_stream.rs` in `examples/log-rocks` opens a `RocksLogStore` in a temporary
directory and appends 16,384 normal entries whose payload is a 256-byte string. Each entry is
stored as 340 bytes of JSON. The entries stay in the RocksDB memtable, where the state machine
reads recently committed entries from. Each read takes 1, 64 or 4,096 entries from the middle of
the log, in two ways:

- **consume**: drops each entry as the stream returns it.
- **collect**: collects the stream into a `Vec<Result<Entry, io::Error>>`, as
  `openraft/src/core/sm/worker/reader.rs` does before it calls `apply()`.

Each way runs with two readers:

- **default**: a wrapper that keeps the default `RaftLogReader::entries_stream()`, which collects
  the range with the store's `try_get_log_entries()` and then streams the `Vec`.
- **RocksLogStore**: the store itself, with its `entries_stream()` override.

The bench ran on this change and on `main` at `cf8cead6a2b515e36d17810594f6c7242f35747b`. For
`main`, a scratch crate held `main`'s `src/lib.rs` with this change's bench. `main` has no
override, so both of its readers run the default implementation over `main`'s
`try_get_log_entries()`.

Before timing, the bench reads each case once to warm up and once more with its counting global
allocator. It prints the Rust heap allocations of that read, counting a reallocation as one, and
how far the allocated bytes rose above their level at the start. The rise includes the collected
`Vec`.

## Method

- Machine: Apple M3 Max (16 cores, 128 GiB), macOS 14.5, rustc 1.102.0-nightly (2026-11-19),
  `rocksdb` crate 0.22.0, release profile.
- criterion 0.8.2 with its defaults: 3 s of warmup and 100 samples over 5 s per case. A read
  completes without waiting, so the bench polls it once with `now_or_never()` and no runtime.
- Three rounds; each ran the bench on this change and then on `main`. The tables give the median
  over runs of criterion's estimate of the mean time per read. For `main`, the median is over
  both readers, which run the same code, so six runs.
- Other builds were running on the machine: the 1-minute load average at the start of a run was
  20 to 38.

## Results

Every run is in [`results/tables.md`](results/tables.md).

### Time of one read

Median µs per read; the last column compares the override with `main`.

| consumer | entries | main | this change, default | this change, RocksLogStore | vs main |
| :-- | --: | --: | --: | --: | --: |
| consume | 1 | 1.22 | 1.01 | 0.94 | −23% |
| consume | 64 | 21.24 | 17.67 | 17.03 | −20% |
| consume | 4,096 | 1,479 | 1,226 | 1,069 | −28% |
| collect | 1 | 1.21 | 1.00 | 1.00 | −17% |
| collect | 64 | 21.35 | 17.68 | 17.28 | −19% |
| collect | 4,096 | 1,543 | 1,264 | 1,241 | −20% |

### Rust heap use of one read

The counts were the same in every round.

| consumer | entries | main allocations | RocksLogStore allocations | main peak bytes | RocksLogStore peak bytes |
| :-- | --: | --: | --: | --: | --: |
| consume | 1 | 8 | 3 | 900 | 264 |
| consume | 64 | 201 | 66 | 21,348 | 264 |
| consume | 4,096 | 12,303 | 4,098 | 1,343,845 | 264 |
| collect | 1 | 9 | 4 | 900 | 552 |
| collect | 64 | 206 | 71 | 25,632 | 21,000 |
| collect | 4,096 | 12,314 | 4,109 | 1,638,432 | 1,343,496 |

## Where the time and allocations went

On `main`, `try_get_log_entries()` reads with `DB::iterator_cf()`, which copies the key and the
value of every entry into two new boxes before the entry is decoded: two allocations per entry
on top of the payload string. That iterator has no upper bound, so when the log goes on past the
range, RocksDB also reads, and the iterator copies, the entry after it before the loop sees the
key and stops.

The new reader uses a raw iterator with the end of the range as its upper bound, and decodes each
entry from the value that RocksDB holds. Without the two copies, a read of 4,096 entries takes
about 100 ns less per entry: 261 ns streamed, against 361 ns on `main`.

A separate criterion run of `serde_json::from_slice()` on one 340-byte entry took 224 ns, at a
load average of 53. Decoding is therefore most of what an entry still costs. A faster encoding
would change the bytes stored in the `logs` column family, which existing databases could not
read, so this change keeps JSON.

## Effect on the apply path

The state-machine worker reads each apply batch with `entries_stream()` and collects it into a
`Vec` before it calls `apply()`, the **collect** rows. For it the change:

- reads a batch 17 to 20% faster: 4,096 entries in 1.24 ms instead of 1.54 ms;
- makes one allocation per entry instead of three;
- holds only the collected entries at its peak, without the second `Vec` that the default
  implementation builds first: 1.34 MB instead of 1.64 MB for 4,096 entries.

Only a consumer that does not collect, such as a custom reader or a future streaming apply
path, gets the constant 264-byte peak of the **consume** rows.

## What these numbers do not show

- Reads of entries that RocksDB has flushed to SST files, through the block cache or from disk,
  were not measured.
- The heap counts cover Rust allocations only. RocksDB allocates its iterators and pinned blocks
  through C++, which the counting allocator does not see.
- The load from other builds adds noise. Most cases varied by 11% or less across runs, but a
  few runs were far slower: one `main` collect run of 4,096 entries took 2.9 ms, and `main`'s
  default reader took 2.05 and 2.94 µs for one entry in two runs, against 1.13 to 1.26 µs in
  the other four. The 1-entry median for `main`, 1.22 µs, is therefore a little high; with its
  `RocksLogStore` runs alone it is 1.16 µs, and the override is 19% faster.
- The bench times reads alone, not a cluster: how much of a write's latency the faster reads
  remove depends on how long `apply()` itself takes.

## Reproduce

From the repository root:

```sh
cargo bench --manifest-path examples/log-rocks/Cargo.toml --bench entries_stream
```

The bench prints the heap table first; criterion then prints the time per read and the
throughput in entries/s. To run it against `main`, put `main`'s `examples/log-rocks/src/lib.rs`
in a scratch copy of the crate next to it, for example `examples/log-rocks-main`, with this
change's `Cargo.toml` and bench, and in that `Cargo.toml` move `futures-util` from
`[dependencies]` to `[dev-dependencies]` and add an empty `[workspace]` table.
