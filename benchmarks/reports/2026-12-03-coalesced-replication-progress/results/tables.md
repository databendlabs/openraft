# Results: replication progress with the heartbeat send time

Run `20261204-015917-0847de21` of `benchmarks/minimal/scripts/write_path.py --runs 10 --diagnostics --variant main=bf897800 --variant coalesce=88a19468`. Load average 4.2 at the start, 4.8 at the end.

10 rounds; latencies in µs; paired change against the first mode, 95% CI.

### writes/s

| row | main | coalesce | coalesce change |
| :-- | --: | --: | --: |
| 1-client/no-delay | 36,609 | 36,904 | +0.6% [−1.2%, +3.1%] |
| 1-client/fast | 5,012 | 5,028 | +0.4% [−0.6%, +1.0%] |
| 1-client/lan | 1,412 | 1,414 | +0.0% [−0.0%, +0.3%] |
| 16-client/lan | 21,240 | 21,286 | +0.3% [−0.3%, +0.5%] |
| 256-client/no-delay | 1,785,938 | 1,805,294 | +1.6% [−0.0%, +4.2%] |
| 256-client/lan | 281,447 | 280,679 | −0.1% [−0.5%, +0.7%] |
| 1024-client/saturated | 305,945 | 305,845 | −0.2% [−1.2%, +0.9%] |

### write p50 µs

| row | main | coalesce | coalesce change |
| :-- | --: | --: | --: |
| 1-client/no-delay | 26 | 26 | −1.4% [−2.9%, +0.5%] |
| 1-client/fast | 199 | 199 | +0.0% [−0.5%, +0.0%] |
| 1-client/lan | 705 | 705 | +0.0% [+0.0%, +0.0%] |
| 16-client/lan | 754 | 754 | +0.0% [−1.1%, +0.5%] |
| 256-client/no-delay | 129 | 129 | +0.4% [−0.8%, +1.6%] |
| 256-client/lan | 901 | 901 | +0.0% [−0.9%, +0.9%] |
| 1024-client/saturated | 3,342 | 3,342 | +0.0% [−0.5%, +1.0%] |

### write p99 µs

| row | main | coalesce | coalesce change |
| :-- | --: | --: | --: |
| 1-client/no-delay | 48 | 51 | +2.7% [−4.0%, +6.4%] |
| 1-client/fast | 231 | 229 | −1.8% [−5.2%, +3.2%] |
| 1-client/lan | 795 | 791 | +0.0% [−2.0%, +1.0%] |
| 16-client/lan | 877 | 877 | +0.0% [−1.8%, +1.4%] |
| 256-client/no-delay | 524 | 330 | −27.1% [−57.6%, +8.2%] |
| 256-client/lan | 1,081 | 1,081 | −1.5% [−2.9%, +0.8%] |
| 1024-client/saturated | 4,080 | 3,998 | −5.1% [−8.1%, +1.2%] |

### peak RSS MB

| row | main | coalesce | coalesce change |
| :-- | --: | --: | --: |
| 1-client/no-delay | 9.6 | 9.6 |  |
| 1-client/fast | 10.1 | 10.0 |  |
| 1-client/lan | 10.6 | 10.4 |  |
| 16-client/lan | 11.9 | 12.0 |  |
| 256-client/no-delay | 21.3 | 21.0 |  |
| 256-client/lan | 21.3 | 21.8 |  |
| 1024-client/saturated | 51.8 | 51.6 |  |

### Leader notifications and RaftCore busy time

From the `runtime-stats` group of the same run: medians over rounds of the leader's notification counts, warmup included, and of RaftCore's busy time.

| row | variant | ReplicationProgress | HeartbeatProgress | all notifications | RaftCore busy ms |
| :-- | :-- | --: | --: | --: | --: |
| 1-client/fast | main | 20,516 | 20,557 | 51,360 | 93 |
| 1-client/fast | coalesce | 20,516 | 40 | 30,842 | 88 |
| 1-client/lan | main | 20,516 | 20,658 | 51,511 | 327 |
| 1-client/lan | coalesce | 20,516 | 141 | 30,994 | 323 |
| 1-client/no-delay | main | 20,508 | 20,514 | 51,291 | 82 |
| 1-client/no-delay | coalesce | 20,500 | 6 | 30,776 | 78 |
| 1024-client/saturated | main | 1,542 | 1,588 | 4,314 | 305 |
| 1024-client/saturated | coalesce | 1,542 | 46 | 2,772 | 307 |
| 16-client/lan | main | 8,692 | 8,756 | 23,296 | 221 |
| 16-client/lan | coalesce | 8,578 | 64 | 14,399 | 216 |
| 256-client/lan | main | 2,142 | 2,160 | 6,126 | 90 |
| 256-client/lan | coalesce | 2,134 | 18 | 3,963 | 89 |
| 256-client/no-delay | main | 2,972 | 2,976 | 8,044 | 51 |
| 256-client/no-delay | coalesce | 3,010 | 4 | 5,188 | 50 |
