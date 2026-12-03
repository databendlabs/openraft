# Results: streaming committed entries to `apply()`

Every comparison pairs main before #2601 (`8e030d93d`, "main") with #2611 (`cbaa86a63`, "#2611").
Medians over rounds; the change is the median of the per-round changes, with its 95% bootstrap
interval. Latencies are of completed requests, in µs.

## Apply-delay grid

`compare.py --apply-delays`, 5 rounds. 1-minute load average 10.9 at the start, 14.6 at the end.

| clients | read µs | I/O µs | entry µs | main writes/s | #2611 writes/s | writes/s change | main p99 | #2611 p99 | p99 change |
| --: | --: | --: | --: | --: | --: | --: | --: | --: | --: |
| 256 | 0 | 0 | 0 | 1,404,085 | 1,348,094 | −6.4% [−23.2%, +16.8%] | 819 | 1,196 | +40.0% [−18.5%, +140.0%] |
| 256 | 500 | 0 | 0 | 190,173 | 195,425 | +1.0% [−7.0%, +5.1%] | 2,163 | 1,835 | −4.3% [−31.6%, +26.1%] |
| 256 | 0 | 500 | 0 | 191,586 | 188,888 | −1.6% [−3.1%, −0.1%] | 1,982 | 1,966 | −0.8% [−25.9%, +29.2%] |
| 256 | 500 | 500 | 0 | 127,530 | 127,877 | +0.9% [−8.1%, +6.5%] | 3,211 | 2,687 | −8.6% [−19.6%, +241.6%] |
| 256 | 1,000 | 0 | 0 | 99,217 | 100,580 | +1.7% [−54.4%, +4.3%] | 3,768 | 3,801 | −0.9% [−36.4%, +650.9%] |
| 256 | 0 | 1,000 | 0 | 97,877 | 95,562 | −3.3% [−29.4%, −2.2%] | 3,834 | 3,867 | +22.9% [+0.9%, +202.9%] |
| 256 | 0 | 0 | 10 | 77,162 | 78,407 | +1.1% [−11.4%, +3.8%] | 4,653 | 4,719 | +10.8% [−40.7%, +150.7%] |
| 256 | 0 | 500 | 10 | 56,993 | 56,306 | −1.3% [−1.6%, +0.7%] | 5,308 | 6,488 | +21.0% [−13.8%, +35.6%] |
| 1 | 0 | 0 | 0 | 28,869 | 30,151 | +0.5% [−9.0%, +14.4%] | 60 | 59 | +1.0% [−19.0%, +9.6%] |
| 1 | 500 | 0 | 0 | 1,441 | 1,429 | −0.8% [−19.8%, +0.3%] | 754 | 827 | +2.2% [−26.5%, +282.1%] |
| 1 | 0 | 500 | 0 | 1,441 | 1,444 | +0.3% [−2.3%, +1.3%] | 754 | 762 | +0.0% [−24.8%, +7.8%] |
| 1 | 500 | 500 | 0 | 738 | 741 | +0.5% [−2.6%, +1.4%] | 1,524 | 1,491 | −6.5% [−17.4%, +47.7%] |
| 1 | 1,000 | 0 | 0 | 743 | 755 | +0.5% [−0.4%, +31.9%] | 1,769 | 1,475 | −4.6% [−81.6%, +0.0%] |
| 1 | 0 | 1,000 | 0 | 756 | 750 | −0.4% [−6.3%, +5.4%] | 1,409 | 1,622 | +9.3% [−44.4%, +120.7%] |
| 1 | 0 | 0 | 10 | 16,580 | 17,560 | +5.9% [−0.4%, +39.3%] | 95 | 93 | −5.4% [−38.0%, +5.8%] |
| 1 | 0 | 500 | 10 | 1,422 | 1,413 | −0.6% [−1.9%, +1.2%] | 778 | 770 | +1.1% [−7.1%, +51.6%] |

## Saturated writes

1,024 clients, unpaced, 3 members, 250 µs append and flush delays, 500 µs network delay, 10
rounds. Load average 14.6 at the start, 24.9 at the end.

| metric | main | #2611 | change |
| :-- | --: | --: | --: |
| writes/s | 281,795 | 297,031 | +0.2% [−19.3%, +9.4%] |
| p50 µs | 3,375 | 3,375 | +0.5% [−2.8%, +15.5%] |
| p99 µs | 6,717 | 5,964 | +25.2% [−70.9%, +93.0%] |
| `apply()` calls on the leader | 1,096 | 1,190 | +2.2% [−4.2%, +29.9%] |
| entries per `apply()` call, p50 and p90 | 1,024 | 1,024 | 0 |
| peak RSS | 511.8 MB | 511.3 MB | |

With the `apply-pipeline` feature, 3 rounds, load average 24.9 to 28.1, the leader's 2,046
sampled calls each took one read of 1,024 entries in both builds. A call started 0.025 ms (main)
and 0.017 ms (#2611) after its read began, and ran 0.170 ms and 0.162 ms.

## One commit of 65,536 entries

One node, one client writing 8 batches of 65,536 entries; each batch is one commit and one
`apply()` call. 10 rounds, load average 28.1 at the start, 24.7 at the end.

| metric | main | #2611 | change |
| :-- | --: | --: | --: |
| writes/s | 4,160,072 | 4,767,947 | +15.8% [+11.7%, +22.2%] |
| p50 µs per batch | 15,335 | 13,304 | −12.4% [−15.2%, −10.1%] |
| p99 µs per batch | 17,558 | 15,524 | −13.6% [−28.1%, −7.3%] |
| peak RSS | 184.4 MB | 165.9 MB | −10.4% |

Peak RSS per round, MB:

| round | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
| :-- | --: | --: | --: | --: | --: | --: | --: | --: | --: | --: |
| main | 183.0 | 193.1 | 194.6 | 192.8 | 170.3 | 197.4 | 170.3 | 183.7 | 185.1 | 171.8 |
| #2611 | 165.8 | 155.3 | 165.9 | 169.4 | 169.5 | 165.1 | 164.2 | 162.5 | 176.7 | 168.3 |

With the `apply-pipeline` feature, 5 rounds, load average 24.7 to 23.2, 40 calls per build
(`apply_spans.py`):

| per `apply()` call, median | main | #2611 |
| :-- | --: | --: |
| log reads | 1 | 64 |
| first read starts → `apply()` starts | 2.389 ms | 0.115 ms |
| `apply()` runs | 2.124 ms | 3.306 ms |
| first read starts → `apply()` returns | 4.431 ms | 3.483 ms |
| peak RSS | 190.3 MB | 175.2 MB |
