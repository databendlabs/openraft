Three rounds; each round ran the bench on this branch and then on `main`. Each cell is the
criterion point estimate of the mean time of one read, in µs, for rounds 1, 2 and 3. On `main`,
`default` and `RocksLogStore` run the same code, the default `entries_stream()`.

## Time of one read

| consumer | entries | main, default | main, RocksLogStore | branch, default | branch, RocksLogStore |
| :-- | --: | --: | --: | --: | --: |
| consume | 1 | 1.17 / 2.94 / 2.05 | 1.16 / 1.26 / 1.13 | 1.01 / 0.98 / 1.39 | 0.97 / 0.94 / 0.86 |
| consume | 64 | 21.16 / 21.33 / 22.13 | 20.98 / 20.76 / 21.54 | 17.67 / 17.66 / 17.80 | 17.23 / 16.90 / 17.03 |
| consume | 4,096 | 1,432 / 1,585 / 1,448 | 1,475 / 1,482 / 1,511 | 1,217 / 1,276 / 1,226 | 1,060 / 1,174 / 1,069 |
| collect | 1 | 1.18 / 1.17 / 1.22 | 1.33 / 1.19 / 1.34 | 1.03 / 1.00 / 0.99 | 1.00 / 0.97 / 1.04 |
| collect | 64 | 21.26 / 21.43 / 21.75 | 21.15 / 21.25 / 21.64 | 17.68 / 17.64 / 17.87 | 18.07 / 17.17 / 17.28 |
| collect | 4,096 | 1,508 / 1,502 / 1,578 | 1,464 / 1,580 / 2,923 | 1,264 / 1,280 / 1,246 | 1,241 / 1,366 / 1,236 |

## Rust heap use of one read

Identical in every round. Allocations count reallocations; peak bytes include the collected `Vec`.

### main

| consumer | entries | default allocations | RocksLogStore allocations | default peak bytes | RocksLogStore peak bytes |
| :-- | --: | --: | --: | --: | --: |
| consume | 1 | 8 | 8 | 900 | 900 |
| collect | 1 | 9 | 9 | 900 | 900 |
| consume | 64 | 201 | 201 | 21348 | 21348 |
| collect | 64 | 206 | 206 | 25632 | 25632 |
| consume | 4096 | 12303 | 12303 | 1343845 | 1343845 |
| collect | 4096 | 12314 | 12314 | 1638432 | 1638432 |

### branch

| consumer | entries | default allocations | RocksLogStore allocations | default peak bytes | RocksLogStore peak bytes |
| :-- | --: | --: | --: | --: | --: |
| consume | 1 | 5 | 3 | 576 | 264 |
| collect | 1 | 6 | 4 | 864 | 552 |
| consume | 64 | 72 | 66 | 21024 | 264 |
| collect | 64 | 77 | 71 | 25632 | 21000 |
| consume | 4096 | 4110 | 4098 | 1343520 | 264 |
| collect | 4096 | 4121 | 4109 | 1638432 | 1343496 |
