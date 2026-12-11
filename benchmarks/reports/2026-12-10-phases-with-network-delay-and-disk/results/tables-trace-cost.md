Medians of the rounds; each ratio compares a run with the h128 run of its round.

## python-c256

| variant | rounds | writes/s | service mean µs | service p50 µs | service p99 µs | nodes CPU µs/write | driver CPU µs/write |
| :-- | --: | --: | --: | --: | --: | --: | --: |
| h128 | 6 | 3,500 | 345 | 295 | 2,163 | 571 | 164 |
| h1 | 6 | +0% (-0 to +0) | +39% (+0 to +48) | +0% (-5 to +13) | +158% (+10 to +213) | -1% (-7 to +9) | +2% (-2 to +14) |
| t1 | 6 | -0% (-0 to +0) | +39% (+3 to +72) | +3% (-6 to +25) | +156% (+10 to +300) | +2% (-10 to +16) | +6% (-4 to +22) |

## rust-c16

| variant | rounds | writes/s | service mean µs | service p50 µs | service p99 µs | nodes CPU µs/write |
| :-- | --: | --: | --: | --: | --: | --: |
| h128 | 3 | 20,000 | 695 | 688 | 1,704 | 175 |
| t128 | 3 | +0% (-0 to +0) | +3% (-1 to +5) | +0% (+0 to +5) | +12% (-14 to +16) | -6% (-8 to +3) |

## rust-c256

| variant | rounds | writes/s | service mean µs | service p50 µs | service p99 µs | nodes CPU µs/write |
| :-- | --: | --: | --: | --: | --: | --: |
| h128 | 9 | 38,000 | 2,914 | 1,573 | 19,923 | 110 |
| t128 | 9 | +0% (-0 to +0) | -1% (-13 to +43) | +4% (-8 to +52) | -5% (-24 to +47) | -0% (-13 to +8) |

