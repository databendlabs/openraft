# Tables

Each traced run's output of `write_trace.py`, µs, and the 1-minute load average at the run's start and end.

## r1-trace

Load: 0.21, 0.42, 0.19 at the start, 0.18, 0.39, 0.18 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 149.0 | 383.4 | 184.9 | 23.6% |
| `leader_intake` | 23.2 | 61.5 | 26.4 | 3.4% |
| `replication_start` | 39.2 | 116.6 | 47.7 | 6.1% |
| `rpc_to_follower` | 118.7 | 344.2 | 131.7 | 16.8% |
| `follower_to_reply` | 148.6 | 559.2 | 183.4 | 23.4% |
| `reply_to_apply` | 35.7 | 68.2 | 37.8 | 4.8% |
| `apply_to_response` | 16.1 | 100.2 | 21.0 | 2.7% |
| `leader_to_client` | 137.6 | 368.1 | 150.4 | 19.2% |
| **total** | 706.3 | 1,441.1 | 783.3 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 34.0 | 112.9 | 43.4 |
|  | `replication_read` | 1.4 | 19.6 | 2.1 |
|  | `request_build` | 1.7 | 20.2 | 2.2 |
| `rpc_to_follower` | `request_encode` | 4.8 | 26.1 | 5.6 |
|  | `request_transport` | 82.2 | 297.4 | 94.2 |
|  | `request_decode` | 5.5 | 7.6 | 5.7 |
|  | `follower_intake` | 25.2 | 48.0 | 26.2 |
| `follower_to_reply` | `follower_flush` | 66.7 | 406.3 | 90.4 |
|  | `follower_answer` | 13.9 | 28.7 | 13.5 |
|  | `response_encode` | 2.1 | 4.1 | 2.2 |
|  | `response_transport` | 62.1 | 304.3 | 73.3 |
|  | `response_decode` | 3.6 | 9.2 | 3.8 |
| `apply_to_response` | `state_machine` | 1.9 | 14.5 | 3.2 |
|  | `response_wakeup` | 5.9 | 97.9 | 17.9 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.4 | 42.5 | 18.0 |
| `enqueued_to_flushed` | 38.8 | 302.4 | 63.9 |
| `flushed_to_persisted` | 33.1 | 187.3 | 38.6 |
| `submit_to_persisted` | 91.3 | 453.6 | 120.4 |
| worker `queued_wait` | 42 | 299 | 67.0 |
| worker `write` | 5 | 25 | 5.5 |
| worker `sync` | 1 | 19 | 0.5 |

Worker counts, whole run: {"1": {"batch_count": 7008, "sync_batch_count": 7008, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.7 | 32.9 | 17.4 |
| `enqueued_to_flushed` | 20.5 | 315.3 | 38.7 |
| `flushed_to_persisted` | 30.0 | 325.4 | 48.9 |
| `submit_to_persisted` | 70.3 | 477.7 | 105.0 |
| worker `queued_wait` | 24 | 310–326 | 42.3 |
| worker `write` | 4 | 11 | 4.4 |
| worker `sync` | 1 | 1–5 | 0.3 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## r2-trace

Load: 0.17, 0.36, 0.18 at the start, 0.35, 0.38, 0.19 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 141.8 | 358.1 | 174.9 | 23.2% |
| `leader_intake` | 22.4 | 62.1 | 25.4 | 3.4% |
| `replication_start` | 35.7 | 121.1 | 43.7 | 5.8% |
| `rpc_to_follower` | 110.1 | 306.8 | 122.1 | 16.2% |
| `follower_to_reply` | 145.4 | 575.0 | 165.9 | 22.0% |
| `reply_to_apply` | 35.7 | 73.4 | 37.3 | 5.0% |
| `apply_to_response` | 15.3 | 95.3 | 20.4 | 2.7% |
| `leader_to_client` | 147.5 | 475.3 | 163.3 | 21.7% |
| **total** | 677.7 | 1,420.5 | 753.0 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 32.0 | 118.0 | 39.9 |
|  | `replication_read` | 1.4 | 4.4 | 1.9 |
|  | `request_build` | 1.8 | 6.6 | 2.0 |
| `rpc_to_follower` | `request_encode` | 4.7 | 17.6 | 5.0 |
|  | `request_transport` | 74.8 | 253.5 | 84.9 |
|  | `request_decode` | 5.5 | 9.7 | 5.6 |
|  | `follower_intake` | 25.1 | 57.9 | 26.6 |
| `follower_to_reply` | `follower_flush` | 65.4 | 344.4 | 77.4 |
|  | `follower_answer` | 13.2 | 38.9 | 13.3 |
|  | `response_encode` | 2.0 | 3.8 | 2.2 |
|  | `response_transport` | 60.1 | 336.6 | 69.2 |
|  | `response_decode` | 3.5 | 9.4 | 3.8 |
| `apply_to_response` | `state_machine` | 2.0 | 19.4 | 3.4 |
|  | `response_wakeup` | 5.7 | 93.2 | 17.0 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.4 | 43.9 | 17.0 |
| `enqueued_to_flushed` | 33.4 | 243.6 | 58.2 |
| `flushed_to_persisted` | 28.8 | 110.8 | 34.4 |
| `submit_to_persisted` | 79.3 | 320.4 | 109.5 |
| worker `queued_wait` | 38 | 246 | 60.9 |
| worker `write` | 4 | 13 | 4.9 |
| worker `sync` | 1 | 4 | 0.3 |

Worker counts, whole run: {"1": {"batch_count": 7007, "sync_batch_count": 7007, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.7 | 42.2 | 17.8 |
| `enqueued_to_flushed` | 19.6 | 266.3 | 29.8 |
| `flushed_to_persisted` | 28.7 | 239.6 | 38.0 |
| `submit_to_persisted` | 68.4 | 438.5 | 85.6 |
| worker `queued_wait` | 23 | 260–271 | 33.8 |
| worker `write` | 4 | 13–15 | 4.4 |
| worker `sync` | 1 | 7 | 0.3 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## r3-trace

Load: 0.26, 0.35, 0.19 at the start, 0.44, 0.38, 0.20 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 150.6 | 399.8 | 184.0 | 23.5% |
| `leader_intake` | 23.5 | 62.5 | 26.8 | 3.4% |
| `replication_start` | 43.1 | 117.8 | 50.0 | 6.4% |
| `rpc_to_follower` | 115.8 | 342.7 | 129.4 | 16.5% |
| `follower_to_reply` | 148.8 | 569.1 | 183.6 | 23.5% |
| `reply_to_apply` | 35.4 | 68.1 | 36.6 | 4.7% |
| `apply_to_response` | 16.4 | 99.6 | 21.9 | 2.8% |
| `leader_to_client` | 137.0 | 376.9 | 150.0 | 19.2% |
| **total** | 701.8 | 1,434.6 | 782.3 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 37.2 | 114.3 | 45.7 |
|  | `replication_read` | 1.4 | 19.8 | 2.1 |
|  | `request_build` | 1.8 | 20.0 | 2.3 |
| `rpc_to_follower` | `request_encode` | 4.7 | 24.1 | 5.4 |
|  | `request_transport` | 79.6 | 292.4 | 92.2 |
|  | `request_decode` | 5.5 | 7.6 | 5.6 |
|  | `follower_intake` | 25.2 | 45.2 | 26.2 |
| `follower_to_reply` | `follower_flush` | 67.3 | 402.5 | 90.1 |
|  | `follower_answer` | 13.9 | 25.9 | 13.6 |
|  | `response_encode` | 2.0 | 3.8 | 2.2 |
|  | `response_transport` | 61.8 | 321.1 | 73.9 |
|  | `response_decode` | 3.6 | 8.6 | 3.8 |
| `apply_to_response` | `state_machine` | 1.9 | 14.0 | 3.0 |
|  | `response_wakeup` | 6.5 | 97.5 | 18.9 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.5 | 40.4 | 18.5 |
| `enqueued_to_flushed` | 35.9 | 293.3 | 59.7 |
| `flushed_to_persisted` | 31.0 | 208.2 | 38.3 |
| `submit_to_persisted` | 88.0 | 454.0 | 116.5 |
| worker `queued_wait` | 40 | 293 | 64.5 |
| worker `write` | 4 | 23 | 5.3 |
| worker `sync` | 1 | 19 | 0.4 |

Worker counts, whole run: {"1": {"batch_count": 7008, "sync_batch_count": 7008, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 16.6 | 30.5 | 17.2 |
| `enqueued_to_flushed` | 20.9 | 317.0 | 39.4 |
| `flushed_to_persisted` | 30.1 | 310.4 | 47.8 |
| `submit_to_persisted` | 70.9 | 471.1 | 104.5 |
| worker `queued_wait` | 25 | 309–314 | 42.9 |
| worker `write` | 4 | 11 | 4.4 |
| worker `sync` | 1 | 2–3 | 0.2 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## busy1-trace

Load: 0.38, 0.37, 0.20 at the start, 4.42, 1.41, 0.56 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 74.4 | 121.6 | 77.2 | 20.4% |
| `leader_intake` | 7.6 | 20.5 | 7.8 | 2.1% |
| `replication_start` | 14.3 | 90.4 | 24.4 | 6.4% |
| `rpc_to_follower` | 67.2 | 108.0 | 65.4 | 17.3% |
| `follower_to_reply` | 61.5 | 96.5 | 63.3 | 16.7% |
| `reply_to_apply` | 15.1 | 30.1 | 15.6 | 4.1% |
| `apply_to_response` | 36.9 | 90.2 | 44.3 | 11.7% |
| `leader_to_client` | 74.8 | 134.3 | 80.4 | 21.2% |
| **total** | 363.3 | 543.7 | 378.5 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 12.2 | 88.1 | 21.9 |
|  | `replication_read` | 0.9 | 1.8 | 1.1 |
|  | `request_build` | 1.1 | 17.0 | 1.4 |
| `rpc_to_follower` | `request_encode` | 2.9 | 19.7 | 3.7 |
|  | `request_transport` | 51.9 | 89.6 | 49.3 |
|  | `request_decode` | 3.0 | 5.9 | 3.4 |
|  | `follower_intake` | 8.2 | 25.9 | 9.0 |
| `follower_to_reply` | `follower_flush` | 24.3 | 46.5 | 26.0 |
|  | `follower_answer` | 4.2 | 20.9 | 4.9 |
|  | `response_encode` | 1.0 | 4.3 | 1.2 |
|  | `response_transport` | 29.0 | 51.4 | 29.3 |
|  | `response_decode` | 1.9 | 5.0 | 2.0 |
| `apply_to_response` | `state_machine` | 1.5 | 4.8 | 1.6 |
|  | `response_wakeup` | 35.3 | 88.2 | 42.7 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 5.7 | 23.3 | 9.4 |
| `enqueued_to_flushed` | 99.4 | 125.4 | 71.1 |
| `flushed_to_persisted` | 5.8 | 92.0 | 15.5 |
| `submit_to_persisted` | 111.2 | 172.7 | 96.0 |
| worker `queued_wait` | 97 | 119 | 69.6 |
| worker `write` | 2 | 8 | 2.0 |
| worker `sync` | 17 | 20 | 0.0 |

Worker counts, whole run: {"1": {"batch_count": 7008, "sync_batch_count": 7008, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 14.0 | 30.5 | 11.4 |
| `enqueued_to_flushed` | 5.4 | 29.8 | 10.6 |
| `flushed_to_persisted` | 3.7 | 19.1 | 4.0 |
| `submit_to_persisted` | 22.9 | 47.4 | 26.0 |
| worker `queued_wait` | 11–13 | 31–32 | 14.5 |
| worker `write` | 1 | 6–17 | 1.8 |
| worker `sync` | 5–16 | 24–44 | 0.0 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## busy2-trace

Load: 4.42, 1.41, 0.56 at the start, 6.32, 2.22, 0.86 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 85.5 | 133.0 | 90.3 | 23.3% |
| `leader_intake` | 6.6 | 21.5 | 8.3 | 2.1% |
| `replication_start` | 25.4 | 91.6 | 26.2 | 6.8% |
| `rpc_to_follower` | 49.5 | 91.1 | 54.3 | 14.0% |
| `follower_to_reply` | 60.2 | 92.0 | 62.0 | 16.0% |
| `reply_to_apply` | 14.2 | 41.8 | 16.3 | 4.2% |
| `apply_to_response` | 34.6 | 83.6 | 41.6 | 10.7% |
| `leader_to_client` | 85.1 | 185.6 | 88.6 | 22.9% |
| **total** | 369.4 | 575.5 | 387.6 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 23.4 | 89.4 | 23.9 |
|  | `replication_read` | 0.9 | 1.8 | 1.0 |
|  | `request_build` | 1.0 | 5.1 | 1.3 |
| `rpc_to_follower` | `request_encode` | 2.8 | 8.7 | 3.2 |
|  | `request_transport` | 36.2 | 71.6 | 40.6 |
|  | `request_decode` | 2.6 | 5.7 | 2.8 |
|  | `follower_intake` | 6.5 | 23.4 | 7.7 |
| `follower_to_reply` | `follower_flush` | 19.2 | 45.0 | 21.4 |
|  | `follower_answer` | 3.6 | 8.6 | 4.1 |
|  | `response_encode` | 0.9 | 6.1 | 1.0 |
|  | `response_transport` | 31.9 | 57.0 | 33.4 |
|  | `response_decode` | 1.7 | 5.3 | 2.0 |
| `apply_to_response` | `state_machine` | 1.3 | 4.7 | 1.5 |
|  | `response_wakeup` | 33.2 | 81.8 | 40.1 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 15.8 | 22.1 | 12.3 |
| `enqueued_to_flushed` | 5.7 | 121.2 | 40.8 |
| `flushed_to_persisted` | 5.5 | 95.7 | 14.6 |
| `submit_to_persisted` | 89.6 | 143.9 | 67.6 |
| worker `queued_wait` | 16 | 116 | 42.0 |
| worker `write` | 1 | 7 | 1.6 |
| worker `sync` | 1 | 36 | 0.0 |

Worker counts, whole run: {"1": {"batch_count": 7008, "sync_batch_count": 7008, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 6.9 | 31.9 | 10.0 |
| `enqueued_to_flushed` | 10.4 | 28.4 | 9.1 |
| `flushed_to_persisted` | 3.8 | 21.8 | 4.0 |
| `submit_to_persisted` | 19.8 | 46.4 | 23.1 |
| worker `queued_wait` | 10–11 | 30–31 | 12.7 |
| worker `write` | 1 | 7 | 1.6 |
| worker `sync` | 4–16 | 20 | 0.0 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7004, "sync_batch_count": 7004, "write_request_count": 7004, "callback_count": 7004}}

## busy3-trace

Load: 6.32, 2.22, 0.86 at the start, 7.59, 3.06, 1.20 at the end.

6000 writes split into hops; 0 could not be matched to every step.

| hop | p50 µs | p99 µs | mean µs | share of mean |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 87.2 | 124.4 | 88.4 | 22.2% |
| `leader_intake` | 7.0 | 21.8 | 8.0 | 2.0% |
| `replication_start` | 26.2 | 85.8 | 32.4 | 8.1% |
| `rpc_to_follower` | 52.4 | 113.0 | 57.2 | 14.3% |
| `follower_to_reply` | 60.6 | 98.1 | 62.1 | 15.6% |
| `reply_to_apply` | 15.2 | 44.6 | 17.0 | 4.3% |
| `apply_to_response` | 35.0 | 82.6 | 43.7 | 11.0% |
| `leader_to_client` | 85.4 | 190.5 | 89.9 | 22.6% |
| **total** | 388.6 | 578.8 | 398.7 | 100.0% |

6000 writes split into parts; 0 lack a step of a part.

| hop | part | p50 µs | p99 µs | mean µs |
| :-- | :-- | --: | --: | --: |
| `replication_start` | `replication_wakeup` | 24.2 | 83.6 | 29.9 |
|  | `replication_read` | 0.9 | 1.9 | 1.0 |
|  | `request_build` | 1.0 | 5.0 | 1.5 |
| `rpc_to_follower` | `request_encode` | 2.9 | 6.1 | 3.2 |
|  | `request_transport` | 37.0 | 89.8 | 41.8 |
|  | `request_decode` | 2.5 | 7.5 | 3.3 |
|  | `follower_intake` | 7.0 | 29.3 | 8.9 |
| `follower_to_reply` | `follower_flush` | 22.0 | 47.8 | 22.9 |
|  | `follower_answer` | 3.7 | 18.9 | 4.3 |
|  | `response_encode` | 0.9 | 5.4 | 1.1 |
|  | `response_transport` | 30.6 | 57.0 | 31.8 |
|  | `response_decode` | 1.9 | 5.0 | 2.0 |
| `apply_to_response` | `state_machine` | 1.4 | 5.1 | 1.6 |
|  | `response_wakeup` | 33.3 | 80.5 | 42.1 |

18000 appends split, over every node; 0 could not be matched.

**leader** (node 1), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 15.3 | 25.6 | 14.3 |
| `enqueued_to_flushed` | 5.9 | 123.5 | 25.2 |
| `flushed_to_persisted` | 6.3 | 94.2 | 28.0 |
| `submit_to_persisted` | 77.5 | 186.4 | 67.5 |
| worker `queued_wait` | 14 | 116 | 28.9 |
| worker `write` | 2 | 10 | 2.5 |
| worker `sync` | 1 | 40 | 0.0 |

Worker counts, whole run: {"1": {"batch_count": 7007, "sync_batch_count": 7007, "write_request_count": 7008, "callback_count": 7008}}

**follower** (node 2, 3), µs:

| stage | p50 | p99 | mean |
| :-- | --: | --: | --: |
| `submit_to_enqueued` | 6.0 | 32.0 | 9.4 |
| `enqueued_to_flushed` | 10.6 | 99.4 | 11.7 |
| `flushed_to_persisted` | 4.0 | 23.4 | 4.9 |
| `submit_to_persisted` | 22.8 | 125.6 | 26.0 |
| worker `queued_wait` | 12–13 | 31–106 | 14.6 |
| worker `write` | 1 | 5–6 | 1.7 |
| worker `sync` | 1 | 5–20 | 0.0 |

Worker counts, whole run: {"2": {"batch_count": 7005, "sync_batch_count": 7005, "write_request_count": 7005, "callback_count": 7005}, "3": {"batch_count": 7002, "sync_batch_count": 7002, "write_request_count": 7002, "callback_count": 7002}}
