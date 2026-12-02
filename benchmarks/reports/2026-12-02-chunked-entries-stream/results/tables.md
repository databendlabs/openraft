Three runs of `cargo bench -p openraft --features bench --bench entries_stream`. Each cell is the
criterion point estimate of the mean time of one read, in µs, for runs 1, 2 and 3. `whole` is one
`try_get_log_entries()` call for the whole range, streamed from a boxed stream, as the default did
before this change; `chunked` is the new default.

## Time of one read

| consumer | entries | whole | chunked |
| :-- | --: | --: | --: |
| first | 1 | 0.064 / 0.053 / 0.053 | 0.047 / 0.047 / 0.047 |
| first | 64 | 1.240 / 1.260 / 1.236 | 1.204 / 1.194 / 1.206 |
| first | 4,096 | 157.2 / 173.5 / 173.1 | 1.199 / 1.187 / 1.216 |
| first | 65,536 | 4,441 / 3,279 / 3,569 | 1.203 / 1.186 / 1.205 |
| consume | 1 | 0.057 / 0.059 / 0.057 | 0.050 / 0.050 / 0.050 |
| consume | 64 | 1.512 / 1.507 / 1.500 | 1.468 / 1.467 / 1.471 |
| consume | 4,096 | 177.6 / 190.2 / 179.9 | 176.6 / 174.6 / 185.6 |
| consume | 65,536 | 4,276 / 3,411 / 3,494 | 2,762 / 2,734 / 2,848 |
| collect | 1 | 0.103 / 0.103 / 0.102 | 0.091 / 0.092 / 0.091 |
| collect | 64 | 1.761 / 1.753 / 1.743 | 1.710 / 1.722 / 1.704 |
| collect | 4,096 | 216.7 / 228.3 / 190.6 | 203.6 / 215.5 / 200.3 |
| collect | 65,536 | 4,378 / 4,037 / 4,184 | 3,989 / 3,632 / 3,712 |

## Chunk cap

One run each with `MAX_CHUNK_ENTRIES` set to 256 and 4,096; the 1,024 column is the median of
the three runs above. µs per read.

| consumer | entries | cap 256 | cap 1,024 | cap 4,096 |
| :-- | --: | --: | --: | --: |
| consume | 4,096 | 155.1 | 176.6 | 172.8 |
| consume | 65,536 | 2,573 | 2,762 | 3,066 |
| collect | 4,096 | 188.8 | 203.6 | 201.5 |
| collect | 65,536 | 4,029 | 3,712 | 4,104 |

## Rust heap use of one read

The same in every run. Allocations count reallocations; peak bytes include the collected `Vec`.

| consumer | entries | whole allocations | chunked allocations | whole peak bytes | chunked peak bytes |
| :-- | --: | --: | --: | --: | --: |
| first | 1 | 3 | 2 | 360 | 328 |
| consume | 1 | 3 | 2 | 360 | 328 |
| collect | 1 | 4 | 3 | 648 | 616 |
| first | 64 | 66 | 65 | 21024 | 20992 |
| consume | 64 | 66 | 65 | 21024 | 20992 |
| collect | 64 | 71 | 70 | 25632 | 25600 |
| first | 4096 | 4098 | 65 | 1343520 | 20992 |
| consume | 4096 | 4098 | 4104 | 1343520 | 409600 |
| collect | 4096 | 4109 | 4115 | 1638432 | 1474560 |
| first | 65536 | 65538 | 65 | 21495840 | 20992 |
| consume | 65536 | 65538 | 65604 | 21495840 | 409600 |
| collect | 65536 | 65553 | 65619 | 26214432 | 21626880 |
