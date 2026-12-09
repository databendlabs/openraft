# Tables

## The standalone probe

Output of `fsync_bench`, with the 1-minute load average before each probe:

```text
 05:08:28 up 21 min,  0 user,  load average: 0.17, 1.42, 0.94
grow writers 1 interval 5000 us  writer 0  n  6000  sync p50   867.0 us  p90  1532.7  p99  1917.8  mean   911.3
grow writers 1 interval 5000 us  all       n  6000  sync p50   867.0 us  p90  1532.7  p99  1917.8  mean   911.3
 05:08:58 up 22 min,  0 user,  load average: 0.17, 1.29, 0.91
grow writers 3 interval 5000 us  writer 0  n  6000  sync p50   653.9 us  p90  1197.8  p99  1582.9  mean   754.8
grow writers 3 interval 5000 us  writer 1  n  6000  sync p50   494.6 us  p90  1043.9  p99  1423.7  mean   603.9
grow writers 3 interval 5000 us  writer 2  n  6000  sync p50   423.5 us  p90   932.7  p99  1324.4  mean   534.0
grow writers 3 interval 5000 us  all       n 18000  sync p50   561.2 us  p90  1078.1  p99  1476.8  mean   630.9
 05:09:28 up 22 min,  0 user,  load average: 0.23, 1.20, 0.89
overwrite writers 1 interval 5000 us  writer 0  n  6000  sync p50   290.7 us  p90   493.0  p99   774.8  mean   330.2
overwrite writers 1 interval 5000 us  all       n  6000  sync p50   290.7 us  p90   493.0  p99   774.8  mean   330.2
 05:09:58 up 23 min,  0 user,  load average: 0.21, 1.10, 0.87
overwrite writers 3 interval 5000 us  writer 0  n  6000  sync p50   312.3 us  p90   459.9  p99   559.5  mean   330.7
overwrite writers 3 interval 5000 us  writer 1  n  6000  sync p50   206.8 us  p90   374.8  p99   598.8  mean   232.2
overwrite writers 3 interval 5000 us  writer 2  n  6000  sync p50   143.2 us  p90   342.1  p99   558.3  mean   197.2
overwrite writers 3 interval 5000 us  all       n 18000  sync p50   255.6 us  p90   417.2  p99   570.3  mean   253.4

On /dev/shm:
grow writers 1 interval 5000 us  writer 0  n  6000  sync p50     0.6 us  p90     0.7  p99     0.7  mean     0.6
grow writers 1 interval 5000 us  all       n  6000  sync p50     0.6 us  p90     0.7  p99     0.7  mean     0.6
```

## The disk

```text
## findmnt
TARGET SOURCE   FSTYPE OPTIONS
/      /dev/vda ext4   rw,relatime,discard
TARGET   SOURCE FSTYPE OPTIONS
/dev/shm tmpfs  tmpfs  rw,nosuid,nodev
## lsblk
NAME   SIZE ROTA TYPE MOUNTPOINT
vda  159.8G    1 disk /
## vda scheduler: [mq-deadline] kyber bfq none
## vda nr_requests: 256
## vda rotational: 1
## vda write_cache: write through
## vda max_sectors_kb: 1280
## vda hw queues: 1
## cpuidle: none menu
## cpu: model name	: Intel(R) Xeon(R) Processor
```

## disk-r1-trace

Load: 0.08, 0.90, 0.81 at the start, 0.52, 0.92, 0.82 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 139.2 | 408.4 | 172.9 | 14.9% |
| `leader_intake` | 23.2 | 48.3 | 25.0 | 2.2% |
| `replication_start` | 36.3 | 106.8 | 42.7 | 3.7% |
| `rpc_to_follower` | 114.7 | 340.4 | 132.5 | 11.4% |
| `follower_to_reply` | 522.3 | 1,345.0 | 568.4 | 49.1% |
| `reply_to_apply` | 41.6 | 95.3 | 44.5 | 3.8% |
| `apply_to_response` | 15.1 | 58.1 | 15.8 | 1.4% |
| `leader_to_client` | 152.8 | 243.3 | 156.7 | 13.5% |
| **total** | 1,099.9 | 2,115.7 | 1,158.5 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 32.4 | 103.9 | 38.8 |
|  | `replication_read` | 1.5 | 4.5 | 1.8 |
|  | `request_build` | 1.9 | 6.5 | 2.0 |
| `rpc_to_follower` | `request_encode` | 4.8 | 16.2 | 5.0 |
|  | `request_transport` | 77.9 | 290.5 | 94.0 |
|  | `request_decode` | 5.7 | 7.8 | 6.0 |
|  | `follower_intake` | 26.0 | 67.0 | 27.5 |
| `follower_to_reply` | `follower_flush` | 430.3 | 1,240.9 | 477.7 |
|  | `follower_answer` | 14.0 | 56.5 | 14.6 |
|  | `response_encode` | 2.2 | 3.8 | 2.4 |
|  | `response_transport` | 64.9 | 137.1 | 69.3 |
|  | `response_decode` | 3.9 | 21.2 | 4.3 |
| `apply_to_response` | `state_machine` | 2.2 | 24.5 | 5.4 |
|  | `response_wakeup` | 5.3 | 55.4 | 10.4 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.4 | 36.6 | 17.1 |
| `enqueued_to_flushed` | 479.4 | 1,388.9 | 543.2 |
| `flushed_to_persisted` | 35.0 | 150.4 | 43.2 |
| `submit_to_persisted` | 538.3 | 1,471.3 | 603.6 |
| worker `queued_wait` | 36 | 266 | 55.3 |
| worker `write` | 11 | 23 | 11.8 |
| worker `sync` | 436 | 1,237 | 485.0 |

Worker counts, whole run: {"1": {"batch_count": 7007, "sync_batch_count": 7007, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 17.1 | 76.9 | 18.9 |
| `enqueued_to_flushed` | 416.2 | 1,194.3 | 446.7 |
| `flushed_to_persisted` | 34.8 | 187.3 | 42.7 |
| `submit_to_persisted` | 474.5 | 1,273.7 | 508.2 |
| worker `queued_wait` | 23 | 228–231 | 35.9 |
| worker `write` | 11 | 150–157 | 22.8 |
| worker `sync` | 361–362 | 1,090–1,105 | 397.5 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## disk-r2-trace

Load: 0.93, 0.97, 0.85 at the start, 0.71, 0.91, 0.83 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 136.2 | 382.3 | 172.9 | 14.4% |
| `leader_intake` | 21.6 | 64.2 | 25.2 | 2.1% |
| `replication_start` | 46.3 | 116.0 | 50.4 | 4.2% |
| `rpc_to_follower` | 121.7 | 343.2 | 137.5 | 11.4% |
| `follower_to_reply` | 537.7 | 1,557.6 | 599.9 | 50.0% |
| `reply_to_apply` | 41.7 | 105.1 | 44.5 | 3.7% |
| `apply_to_response` | 15.1 | 60.1 | 15.8 | 1.3% |
| `leader_to_client` | 149.1 | 250.2 | 154.3 | 12.9% |
| **total** | 1,114.7 | 2,311.2 | 1,200.6 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 40.5 | 112.1 | 45.7 |
|  | `replication_read` | 1.5 | 19.2 | 2.3 |
|  | `request_build` | 1.8 | 20.0 | 2.4 |
| `rpc_to_follower` | `request_encode` | 4.9 | 25.4 | 6.1 |
|  | `request_transport` | 83.3 | 293.6 | 97.7 |
|  | `request_decode` | 5.7 | 9.9 | 6.0 |
|  | `follower_intake` | 25.9 | 66.3 | 27.6 |
| `follower_to_reply` | `follower_flush` | 448.1 | 1,443.8 | 508.5 |
|  | `follower_answer` | 14.1 | 58.2 | 14.5 |
|  | `response_encode` | 2.2 | 5.4 | 2.4 |
|  | `response_transport` | 64.1 | 149.6 | 70.0 |
|  | `response_decode` | 4.0 | 21.3 | 4.4 |
| `apply_to_response` | `state_machine` | 2.2 | 17.6 | 5.4 |
|  | `response_wakeup` | 5.3 | 57.5 | 10.4 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.7 | 41.3 | 19.1 |
| `enqueued_to_flushed` | 498.7 | 1,588.1 | 581.2 |
| `flushed_to_persisted` | 35.4 | 171.1 | 44.2 |
| `submit_to_persisted` | 560.3 | 1,654.0 | 644.6 |
| worker `queued_wait` | 42 | 260 | 59.0 |
| worker `write` | 11 | 35 | 13.4 |
| worker `sync` | 446 | 1,435 | 519.4 |

Worker counts, whole run: {"1": {"batch_count": 7008, "sync_batch_count": 7008, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 17.2 | 75.4 | 18.9 |
| `enqueued_to_flushed` | 429.4 | 1,403.0 | 478.0 |
| `flushed_to_persisted` | 34.9 | 213.3 | 43.9 |
| `submit_to_persisted` | 488.4 | 1,504.7 | 540.7 |
| worker `queued_wait` | 24 | 254–263 | 38.8 |
| worker `write` | 13 | 297–317 | 45.7 |
| worker `sync` | 339 | 1,276–1,307 | 403.9 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## disk-r3-trace

Load: 1.02, 0.94, 0.85 at the start, 1.01, 0.95, 0.85 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 136.4 | 381.6 | 176.9 | 14.6% |
| `leader_intake` | 21.6 | 63.6 | 24.9 | 2.1% |
| `replication_start` | 36.6 | 126.1 | 44.6 | 3.7% |
| `rpc_to_follower` | 127.2 | 364.4 | 143.0 | 11.8% |
| `follower_to_reply` | 544.1 | 1,559.8 | 606.9 | 50.1% |
| `reply_to_apply` | 41.6 | 109.6 | 44.4 | 3.7% |
| `apply_to_response` | 15.5 | 57.4 | 16.0 | 1.3% |
| `leader_to_client` | 149.0 | 236.2 | 153.5 | 12.7% |
| **total** | 1,126.5 | 2,321.7 | 1,210.3 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 32.5 | 123.0 | 40.7 |
|  | `replication_read` | 1.5 | 4.5 | 1.9 |
|  | `request_build` | 1.8 | 6.7 | 2.0 |
| `rpc_to_follower` | `request_encode` | 4.7 | 23.6 | 5.2 |
|  | `request_transport` | 89.9 | 315.9 | 103.5 |
|  | `request_decode` | 5.7 | 24.9 | 6.4 |
|  | `follower_intake` | 26.1 | 65.1 | 27.9 |
| `follower_to_reply` | `follower_flush` | 453.9 | 1,450.0 | 515.7 |
|  | `follower_answer` | 14.2 | 54.6 | 14.5 |
|  | `response_encode` | 2.2 | 5.2 | 2.4 |
|  | `response_transport` | 64.5 | 142.9 | 70.0 |
|  | `response_decode` | 3.9 | 14.8 | 4.3 |
| `apply_to_response` | `state_machine` | 2.2 | 17.2 | 5.5 |
|  | `response_wakeup` | 5.3 | 54.9 | 10.5 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.3 | 43.2 | 17.2 |
| `enqueued_to_flushed` | 503.4 | 1,578.9 | 587.0 |
| `flushed_to_persisted` | 35.3 | 185.0 | 44.3 |
| `submit_to_persisted` | 562.2 | 1,654.2 | 648.5 |
| worker `queued_wait` | 37 | 246 | 55.4 |
| worker `write` | 11 | 35 | 12.4 |
| worker `sync` | 455 | 1,431 | 527.7 |

Worker counts, whole run: {"1": {"batch_count": 7007, "sync_batch_count": 7007, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 17.1 | 75.9 | 18.8 |
| `enqueued_to_flushed` | 434.6 | 1,411.6 | 485.2 |
| `flushed_to_persisted` | 34.9 | 212.2 | 44.1 |
| `submit_to_persisted` | 492.2 | 1,497.7 | 548.2 |
| worker `queued_wait` | 24 | 249–263 | 38.8 |
| worker `write` | 11–14 | 92–348 | 32.4 |
| worker `sync` | 339–393 | 1,267–1,320 | 424.0 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## lead-r1-trace

Load: 1.14, 1.03, 0.86 at the start, 0.77, 0.95, 0.84 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 155.0 | 412.8 | 189.8 | 21.5% |
| `leader_intake` | 23.6 | 39.8 | 25.5 | 2.9% |
| `replication_start` | 36.5 | 108.6 | 44.8 | 5.1% |
| `rpc_to_follower` | 118.4 | 343.4 | 135.4 | 15.3% |
| `follower_to_reply` | 157.5 | 478.0 | 178.3 | 20.2% |
| `reply_to_apply` | 84.5 | 450.2 | 110.3 | 12.5% |
| `apply_to_response` | 21.1 | 94.1 | 26.7 | 3.0% |
| `leader_to_client` | 157.2 | 463.4 | 171.6 | 19.4% |
| **total** | 810.5 | 1,654.0 | 882.3 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 32.7 | 105.5 | 40.9 |
|  | `replication_read` | 1.4 | 4.4 | 1.9 |
|  | `request_build` | 1.8 | 6.7 | 2.0 |
| `rpc_to_follower` | `request_encode` | 4.9 | 16.4 | 5.1 |
|  | `request_transport` | 81.0 | 295.0 | 96.5 |
|  | `request_decode` | 5.7 | 9.0 | 6.0 |
|  | `follower_intake` | 26.5 | 62.6 | 27.9 |
| `follower_to_reply` | `follower_flush` | 69.2 | 304.4 | 83.6 |
|  | `follower_answer` | 13.8 | 37.5 | 14.0 |
|  | `response_encode` | 2.1 | 3.9 | 2.3 |
|  | `response_transport` | 64.3 | 245.6 | 74.1 |
|  | `response_decode` | 3.8 | 15.9 | 4.3 |
| `apply_to_response` | `state_machine` | 1.9 | 13.8 | 2.5 |
|  | `response_wakeup` | 18.6 | 92.5 | 24.2 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.6 | 22.2 | 16.8 |
| `enqueued_to_flushed` | 521.4 | 1,423.4 | 600.2 |
| `flushed_to_persisted` | 25.2 | 110.7 | 27.1 |
| `submit_to_persisted` | 561.7 | 1,483.4 | 644.2 |
| worker `queued_wait` | 39 | 281 | 69.6 |
| worker `write` | 12 | 21 | 12.3 |
| worker `sync` | 459 | 1,280 | 527.5 |

Worker counts, whole run: {"1": {"batch_count": 7007, "sync_batch_count": 7007, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 17.2 | 67.6 | 18.6 |
| `enqueued_to_flushed` | 20.5 | 246.8 | 34.2 |
| `flushed_to_persisted` | 31.0 | 247.5 | 43.5 |
| `submit_to_persisted` | 74.3 | 373.2 | 96.3 |
| worker `queued_wait` | 23–24 | 240–248 | 38.3 |
| worker `write` | 4 | 11 | 4.6 |
| worker `sync` | 1 | 1 | 0.3 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## lead-r2-trace

Load: 0.66, 0.87, 0.82 at the start, 1.11, 0.95, 0.85 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 143.6 | 358.1 | 177.3 | 20.5% |
| `leader_intake` | 23.1 | 60.1 | 25.6 | 3.0% |
| `replication_start` | 36.5 | 118.6 | 44.6 | 5.1% |
| `rpc_to_follower` | 117.7 | 319.5 | 131.8 | 15.2% |
| `follower_to_reply` | 158.5 | 536.7 | 176.6 | 20.4% |
| `reply_to_apply` | 87.4 | 428.5 | 108.6 | 12.5% |
| `apply_to_response` | 23.6 | 92.4 | 28.5 | 3.3% |
| `leader_to_client` | 156.6 | 459.4 | 173.7 | 20.0% |
| **total** | 811.0 | 1,491.7 | 866.8 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 32.7 | 114.1 | 40.7 |
|  | `replication_read` | 1.4 | 4.5 | 1.9 |
|  | `request_build` | 1.9 | 6.8 | 2.1 |
| `rpc_to_follower` | `request_encode` | 4.9 | 19.7 | 5.3 |
|  | `request_transport` | 80.0 | 265.3 | 92.0 |
|  | `request_decode` | 5.7 | 22.5 | 6.1 |
|  | `follower_intake` | 26.3 | 64.3 | 28.4 |
| `follower_to_reply` | `follower_flush` | 69.1 | 311.8 | 80.7 |
|  | `follower_answer` | 13.6 | 43.2 | 13.9 |
|  | `response_encode` | 2.1 | 3.8 | 2.3 |
|  | `response_transport` | 65.2 | 290.0 | 75.3 |
|  | `response_decode` | 4.0 | 21.2 | 4.4 |
| `apply_to_response` | `state_machine` | 1.9 | 21.4 | 2.7 |
|  | `response_wakeup` | 20.4 | 90.6 | 25.8 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.7 | 43.5 | 17.4 |
| `enqueued_to_flushed` | 524.8 | 1,266.2 | 594.8 |
| `flushed_to_persisted` | 24.9 | 110.0 | 26.3 |
| `submit_to_persisted` | 565.6 | 1,332.1 | 638.6 |
| worker `queued_wait` | 39 | 240 | 61.2 |
| worker `write` | 11 | 36 | 12.4 |
| worker `sync` | 470 | 1,180 | 530.4 |

Worker counts, whole run: {"1": {"batch_count": 7008, "sync_batch_count": 7008, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 17.3 | 72.1 | 19.3 |
| `enqueued_to_flushed` | 20.3 | 236.4 | 31.8 |
| `flushed_to_persisted` | 31.0 | 255.8 | 41.2 |
| `submit_to_persisted` | 74.7 | 424.2 | 92.3 |
| worker `queued_wait` | 24 | 233–256 | 36.3 |
| worker `write` | 4 | 20–23 | 4.6 |
| worker `sync` | 1 | 13–22 | 0.3 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## lead-r3-trace

Load: 0.98, 0.94, 0.85 at the start, 0.67, 0.87, 0.83 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 155.6 | 413.6 | 192.3 | 21.6% |
| `leader_intake` | 24.4 | 40.4 | 26.1 | 2.9% |
| `replication_start` | 36.5 | 108.9 | 45.1 | 5.1% |
| `rpc_to_follower` | 120.5 | 347.5 | 139.2 | 15.6% |
| `follower_to_reply` | 158.9 | 485.9 | 181.4 | 20.4% |
| `reply_to_apply` | 84.3 | 424.0 | 108.6 | 12.2% |
| `apply_to_response` | 20.8 | 96.9 | 26.7 | 3.0% |
| `leader_to_client` | 156.8 | 476.9 | 169.9 | 19.1% |
| **total** | 816.4 | 1,678.6 | 889.4 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 32.6 | 105.8 | 41.3 |
|  | `replication_read` | 1.4 | 4.4 | 1.8 |
|  | `request_build` | 1.8 | 6.8 | 2.0 |
| `rpc_to_follower` | `request_encode` | 5.0 | 15.4 | 5.1 |
|  | `request_transport` | 82.4 | 291.4 | 99.2 |
|  | `request_decode` | 5.8 | 7.7 | 6.1 |
|  | `follower_intake` | 27.3 | 67.2 | 28.8 |
| `follower_to_reply` | `follower_flush` | 69.5 | 315.7 | 85.4 |
|  | `follower_answer` | 14.3 | 38.3 | 14.1 |
|  | `response_encode` | 2.1 | 3.9 | 2.4 |
|  | `response_transport` | 65.4 | 235.2 | 75.2 |
|  | `response_decode` | 3.9 | 13.3 | 4.4 |
| `apply_to_response` | `state_machine` | 2.0 | 15.2 | 2.6 |
|  | `response_wakeup` | 17.9 | 95.2 | 24.1 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.7 | 22.3 | 16.9 |
| `enqueued_to_flushed` | 510.7 | 1,418.8 | 598.1 |
| `flushed_to_persisted` | 25.2 | 88.2 | 25.8 |
| `submit_to_persisted` | 551.2 | 1,480.3 | 640.8 |
| worker `queued_wait` | 39 | 278 | 68.7 |
| worker `write` | 12 | 22 | 12.3 |
| worker `sync` | 454 | 1,286 | 525.3 |

Worker counts, whole run: {"1": {"batch_count": 7007, "sync_batch_count": 7007, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 17.3 | 61.8 | 18.6 |
| `enqueued_to_flushed` | 20.4 | 252.1 | 35.1 |
| `flushed_to_persisted` | 31.1 | 254.3 | 43.8 |
| `submit_to_persisted` | 74.3 | 403.9 | 97.5 |
| worker `queued_wait` | 23–24 | 239–261 | 38.9 |
| worker `write` | 4 | 11–12 | 4.6 |
| worker `sync` | 1 | 1 | 0.3 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## f2-r1-trace

Load: 0.77, 0.95, 0.84 at the start, 0.93, 0.97, 0.85 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 140.0 | 370.3 | 173.2 | 22.1% |
| `leader_intake` | 19.6 | 44.0 | 23.6 | 3.0% |
| `replication_start` | 38.0 | 121.7 | 46.2 | 5.9% |
| `rpc_to_follower` | 112.0 | 333.0 | 129.7 | 16.6% |
| `follower_to_reply` | 153.3 | 541.3 | 174.3 | 22.2% |
| `reply_to_apply` | 38.1 | 105.8 | 41.4 | 5.3% |
| `apply_to_response` | 17.0 | 71.5 | 20.7 | 2.6% |
| `leader_to_client` | 156.6 | 401.2 | 174.2 | 22.2% |
| **total** | 727.7 | 1,422.2 | 783.2 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 33.6 | 119.1 | 42.3 |
|  | `replication_read` | 1.5 | 4.2 | 1.9 |
|  | `request_build` | 1.7 | 6.8 | 1.9 |
| `rpc_to_follower` | `request_encode` | 4.6 | 15.2 | 4.8 |
|  | `request_transport` | 76.0 | 279.9 | 91.5 |
|  | `request_decode` | 5.7 | 7.8 | 5.9 |
|  | `follower_intake` | 25.5 | 61.8 | 27.5 |
| `follower_to_reply` | `follower_flush` | 67.4 | 327.8 | 82.0 |
|  | `follower_answer` | 12.6 | 54.2 | 13.9 |
|  | `response_encode` | 2.0 | 4.0 | 2.3 |
|  | `response_transport` | 63.4 | 255.6 | 71.9 |
|  | `response_decode` | 3.7 | 10.3 | 4.1 |
| `apply_to_response` | `state_machine` | 2.0 | 30.5 | 4.4 |
|  | `response_wakeup` | 5.8 | 67.3 | 16.3 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.2 | 23.3 | 16.7 |
| `enqueued_to_flushed` | 30.5 | 222.6 | 48.8 |
| `flushed_to_persisted` | 27.6 | 118.4 | 32.9 |
| `submit_to_persisted` | 74.4 | 323.4 | 98.5 |
| worker `queued_wait` | 34 | 222 | 52.2 |
| worker `write` | 4 | 11 | 4.7 |
| worker `sync` | 1 | 2 | 0.3 |

Worker counts, whole run: {"1": {"batch_count": 7007, "sync_batch_count": 7007, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.8 | 42.4 | 17.8 |
| `enqueued_to_flushed` | 323.6 | 1,039.4 | 269.5 |
| `flushed_to_persisted` | 30.6 | 211.2 | 38.2 |
| `submit_to_persisted` | 381.8 | 1,118.3 | 325.5 |
| worker `queued_wait` | 22–24 | 203–211 | 32.1 |
| worker `write` | 4–11 | 13–35 | 8.2 |
| worker `sync` | 1–431 | 2–1,066 | 238.4 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## f2-r2-trace

Load: 1.11, 0.95, 0.85 at the start, 1.02, 0.94, 0.85 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 141.5 | 396.0 | 174.6 | 22.5% |
| `leader_intake` | 21.4 | 41.4 | 24.1 | 3.1% |
| `replication_start` | 39.0 | 110.8 | 46.9 | 6.1% |
| `rpc_to_follower` | 113.2 | 366.3 | 134.2 | 17.3% |
| `follower_to_reply` | 147.1 | 505.5 | 171.5 | 22.1% |
| `reply_to_apply` | 38.5 | 107.6 | 41.3 | 5.3% |
| `apply_to_response` | 17.0 | 68.0 | 19.6 | 2.5% |
| `leader_to_client` | 148.1 | 372.9 | 163.0 | 21.0% |
| **total** | 716.4 | 1,414.0 | 775.2 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 34.6 | 107.9 | 42.9 |
|  | `replication_read` | 1.6 | 4.6 | 2.0 |
|  | `request_build` | 1.8 | 6.8 | 2.0 |
| `rpc_to_follower` | `request_encode` | 4.8 | 16.7 | 5.0 |
|  | `request_transport` | 76.9 | 316.8 | 96.2 |
|  | `request_decode` | 5.8 | 7.6 | 5.9 |
|  | `follower_intake` | 26.0 | 45.0 | 27.2 |
| `follower_to_reply` | `follower_flush` | 65.1 | 358.5 | 83.2 |
|  | `follower_answer` | 11.8 | 54.9 | 13.0 |
|  | `response_encode` | 2.0 | 3.7 | 2.3 |
|  | `response_transport` | 60.7 | 224.3 | 68.9 |
|  | `response_decode` | 3.8 | 8.7 | 4.1 |
| `apply_to_response` | `state_machine` | 2.1 | 16.9 | 4.8 |
|  | `response_wakeup` | 5.7 | 64.8 | 14.8 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.6 | 25.9 | 17.2 |
| `enqueued_to_flushed` | 33.8 | 262.8 | 56.4 |
| `flushed_to_persisted` | 27.9 | 103.6 | 31.5 |
| `submit_to_persisted` | 77.9 | 352.8 | 105.1 |
| worker `queued_wait` | 37 | 268 | 58.7 |
| worker `write` | 4 | 10 | 4.7 |
| worker `sync` | 1 | 3 | 0.4 |

Worker counts, whole run: {"1": {"batch_count": 7008, "sync_batch_count": 7008, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.9 | 30.5 | 17.5 |
| `enqueued_to_flushed` | 302.8 | 1,053.2 | 256.3 |
| `flushed_to_persisted` | 30.1 | 204.8 | 37.2 |
| `submit_to_persisted` | 371.2 | 1,128.9 | 311.0 |
| worker `queued_wait` | 21–23 | 206–216 | 32.4 |
| worker `write` | 4–11 | 10–20 | 8.0 |
| worker `sync` | 1–414 | 1–1,109 | 224.6 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## f2-r3-trace

Load: 0.69, 0.87, 0.83 at the start, 0.61, 0.84, 0.82 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 154.6 | 390.8 | 187.3 | 23.3% |
| `leader_intake` | 20.6 | 64.2 | 24.3 | 3.0% |
| `replication_start` | 38.2 | 118.6 | 46.4 | 5.8% |
| `rpc_to_follower` | 115.2 | 383.9 | 136.5 | 17.0% |
| `follower_to_reply` | 151.0 | 595.2 | 183.4 | 22.8% |
| `reply_to_apply` | 37.8 | 101.3 | 40.7 | 5.1% |
| `apply_to_response` | 17.2 | 71.6 | 20.7 | 2.6% |
| `leader_to_client` | 147.3 | 375.1 | 163.8 | 20.4% |
| **total** | 737.4 | 1,467.8 | 803.1 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 33.9 | 114.3 | 42.6 |
|  | `replication_read` | 1.5 | 4.5 | 2.0 |
|  | `request_build` | 1.7 | 6.8 | 1.9 |
| `rpc_to_follower` | `request_encode` | 4.7 | 17.1 | 5.0 |
|  | `request_transport` | 78.0 | 340.3 | 97.9 |
|  | `request_decode` | 5.7 | 11.4 | 5.9 |
|  | `follower_intake` | 26.3 | 47.1 | 27.6 |
| `follower_to_reply` | `follower_flush` | 67.9 | 427.0 | 92.0 |
|  | `follower_answer` | 13.0 | 34.2 | 13.4 |
|  | `response_encode` | 2.0 | 3.7 | 2.2 |
|  | `response_transport` | 61.6 | 277.4 | 71.9 |
|  | `response_decode` | 3.7 | 8.5 | 3.9 |
| `apply_to_response` | `state_machine` | 2.1 | 17.3 | 4.5 |
|  | `response_wakeup` | 5.8 | 67.8 | 16.1 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.4 | 37.9 | 17.0 |
| `enqueued_to_flushed` | 31.3 | 274.0 | 54.5 |
| `flushed_to_persisted` | 27.8 | 129.9 | 33.5 |
| `submit_to_persisted` | 75.4 | 407.3 | 104.9 |
| worker `queued_wait` | 35 | 283 | 57.7 |
| worker `write` | 4 | 11 | 4.8 |
| worker `sync` | 1 | 2 | 0.3 |

Worker counts, whole run: {"1": {"batch_count": 7007, "sync_batch_count": 7007, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.9 | 31.0 | 17.6 |
| `enqueued_to_flushed` | 311.7 | 1,211.4 | 268.9 |
| `flushed_to_persisted` | 30.6 | 228.6 | 39.9 |
| `submit_to_persisted` | 380.5 | 1,284.6 | 326.3 |
| worker `queued_wait` | 22–24 | 234–249 | 36.3 |
| worker `write` | 4–11 | 11–22 | 8.2 |
| worker `sync` | 1–413 | 1–1,246 | 232.7 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## Per node

```text
shared           r1 write p50 1100.0 mean 1158.5 quorum {'3': 2932, '2': 3068}
    n1 persisted p50  538.4 p99  1474.5  sync p50  436 p99  1237  write p50  11  qwait p50  36
    n2 persisted p50  475.7 p99  1296.9  sync p50  362 p99  1105  write p50  11  qwait p50  23
    n3 persisted p50  473.5 p99  1271.6  sync p50  361 p99  1090  write p50  11  qwait p50  23
shared           r2 write p50 1114.8 mean 1200.6 quorum {'2': 3066, '3': 2934}
    n1 persisted p50  560.4 p99  1661.5  sync p50  446 p99  1435  write p50  11  qwait p50  42
    n2 persisted p50  487.1 p99  1504.9  sync p50  339 p99  1307  write p50  13  qwait p50  24
    n3 persisted p50  489.6 p99  1509.1  sync p50  339 p99  1276  write p50  13  qwait p50  24
shared           r3 write p50 1126.5 mean 1210.3 quorum {'3': 3079, '2': 2921}
    n1 persisted p50  562.3 p99  1655.0  sync p50  455 p99  1431  write p50  11  qwait p50  37
    n2 persisted p50  496.1 p99  1499.5  sync p50  339 p99  1267  write p50  14  qwait p50  24
    n3 persisted p50  488.2 p99  1494.1  sync p50  393 p99  1320  write p50  11  qwait p50  24
leader only      r1 write p50  810.6 mean  882.3 quorum {'2': 3074, '3': 2926}
    n1 persisted p50  561.9 p99  1483.5  sync p50  459 p99  1280  write p50  12  qwait p50  39
    n2 persisted p50   74.2 p99   366.0  sync p50    1 p99     1  write p50   4  qwait p50  23
    n3 persisted p50   74.4 p99   380.5  sync p50    1 p99     1  write p50   4  qwait p50  24
leader only      r2 write p50  811.0 mean  866.8 quorum {'2': 2946, '3': 3054}
    n1 persisted p50  565.6 p99  1333.5  sync p50  470 p99  1180  write p50  11  qwait p50  39
    n2 persisted p50   75.3 p99   440.1  sync p50    1 p99    22  write p50   4  qwait p50  24
    n3 persisted p50   74.3 p99   412.0  sync p50    1 p99    13  write p50   4  qwait p50  24
leader only      r3 write p50  816.6 mean  889.4 quorum {'2': 2989, '3': 3011}
    n1 persisted p50  551.2 p99  1484.1  sync p50  454 p99  1286  write p50  12  qwait p50  39
    n2 persisted p50   74.5 p99   434.5  sync p50    1 p99     1  write p50   4  qwait p50  24
    n3 persisted p50   74.1 p99   384.7  sync p50    1 p99     1  write p50   4  qwait p50  23
follower 2 only  r1 write p50  727.7 mean  783.2 quorum {'3': 5993, '2': 7}
    n1 persisted p50   74.5 p99   324.6  sync p50    1 p99     2  write p50   4  qwait p50  34
    n2 persisted p50  513.7 p99  1185.5  sync p50  431 p99  1066  write p50  11  qwait p50  24
    n3 persisted p50   67.4 p99   318.6  sync p50    1 p99     2  write p50   4  qwait p50  22
follower 2 only  r2 write p50  716.6 mean  775.2 quorum {'3': 5992, '2': 8}
    n1 persisted p50   77.9 p99   353.5  sync p50    1 p99     3  write p50   4  qwait p50  37
    n2 persisted p50  493.4 p99  1263.8  sync p50  414 p99  1109  write p50  11  qwait p50  23
    n3 persisted p50   65.1 p99   349.6  sync p50    1 p99     1  write p50   4  qwait p50  21
follower 2 only  r3 write p50  737.5 mean  803.1 quorum {'3': 5992, '2': 8}
    n1 persisted p50   75.4 p99   413.0  sync p50    1 p99     2  write p50   4  qwait p50  35
    n2 persisted p50  492.8 p99  1409.8  sync p50  413 p99  1246  write p50  11  qwait p50  24
    n3 persisted p50   67.9 p99   425.5  sync p50    1 p99     1  write p50   4  qwait p50  22
```
