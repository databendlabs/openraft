# Tables

Medians over five rounds, µs, printed by [`analyze.py`](analyze.py) from each run's stderr and JSON report. A run's 1-minute load average was recorded before it.

## Mac

```text

## none: 5 rounds, load 1.9–2.3, client p50 37 µs
stage p50: 1 4, 2 0, 3 0, 4 12, 5 6, 1~5 24

## append: 5 rounds, load 1.9–2.4, client p50 117 µs
stage p50: 1 3, 2 0, 3 38, 4 52, 5 3, 1~5 100
  append           requested   20.0  actual mean   44.3 p50   41.0  over  24.3 = dispatch  4.3 + sleep over  12.7 + resume  7.3

## flush: 5 rounds, load 1.9–2.6, client p50 401 µs
stage p50: 1 7, 2 0, 3 352, 4 16, 5 16, 1~5 385
  flush            requested  191.7  actual mean  322.2 p50  327.7  over 130.5 = dispatch 15.8 + sleep over 104.4 + resume  9.8

## network: 5 rounds, load 2.1–2.6, client p50 348 µs
stage p50: 1 3, 2 0, 3 0, 4 351, 5 6, 1~5 352
  network_request  requested   99.2  actual mean  167.8 p50  172.0  over  68.6 = dispatch  7.4 + sleep over  54.8 + resume  6.3
  network_response requested   99.4  actual mean  167.8 p50  172.0  over  68.4 = dispatch  7.9 + sleep over  54.6 + resume  5.9
  link request     taken→yielded mean  159.2 p50  163.8  late 50%
  link response    taken→yielded mean  168.7 p50  172.0  late 50%

## apply-read: 5 rounds, load 2.0–2.6, client p50 123 µs
stage p50: 1 3, 2 0, 3 0, 4 10, 5 102, 1~5 116
  apply_read       requested   50.0  actual mean   93.1 p50   94.2  over  43.1 = dispatch  7.4 + sleep over  29.4 + resume  6.3

## apply-io: 5 rounds, load 2.0–2.4, client p50 197 µs
stage p50: 1 2, 2 0, 3 0, 4 10, 5 176, 1~5 187
  apply_io         requested  100.0  actual mean  168.6 p50  172.0  over  68.6 = dispatch  7.4 + sleep over  54.8 + resume  6.4

## lan: 5 rounds, load 2.0–2.4, client p50 1008 µs
stage p50: 1 5, 2 0, 3 343, 4 365, 5 281, 1~5 963
  append           requested   20.0  actual mean   41.4 p50   43.0  over  21.4 = dispatch  4.4 + sleep over  12.9 + resume  4.2
  apply_io         requested  100.0  actual mean  163.7 p50  163.8  over  63.7 = dispatch  4.9 + sleep over  53.8 + resume  4.9
  apply_read       requested   50.0  actual mean   88.9 p50   94.2  over  38.9 = dispatch  8.7 + sleep over  25.2 + resume  5.1
  flush            requested  196.7  actual mean  302.5 p50  311.3  over 105.8 = dispatch  6.5 + sleep over  94.4 + resume  4.9
  network_request  requested   99.4  actual mean  161.9 p50  172.0  over  62.5 = dispatch  8.5 + sleep over  48.4 + resume  5.6
  network_response requested   99.6  actual mean  158.8 p50  163.8  over  59.2 = dispatch  6.6 + sleep over  44.8 + resume  7.9
  link request     taken→yielded mean  162.7 p50  172.0  late 0%
  link response    taken→yielded mean  159.4 p50  163.8  late 0%
```

## Linux VM

```text

## none: 5 rounds, load 1.4–2.1, client p50 51 µs
stage p50: 1 3, 2 0, 3 1, 4 23, 5 17, 1~5 48

## append: 5 rounds, load 1.4–2.1, client p50 303 µs
stage p50: 1 3, 2 0, 3 121, 4 150, 5 17, 1~5 292
  append           requested   20.0  actual mean  118.8 p50  118.8  over  98.8 = dispatch 15.2 + sleep over  61.5 + resume 22.1

## flush: 5 rounds, load 1.3–2.0, client p50 406 µs
stage p50: 1 4, 2 0, 3 349, 4 16, 5 26, 1~5 401
  flush            requested  190.3  actual mean  321.6 p50  327.7  over 131.3 = dispatch 29.7 + sleep over  73.8 + resume 27.8

## network: 5 rounds, load 1.2–2.0, client p50 463 µs
stage p50: 1 5, 2 0, 3 1, 4 421, 5 17, 1~5 459
  network_request  requested   97.9  actual mean  211.3 p50  213.0  over 113.6 = dispatch 22.7 + sleep over  65.2 + resume 25.8
  network_response requested   97.7  actual mean  209.0 p50  213.0  over 111.3 = dispatch 19.8 + sleep over  65.1 + resume 26.5
  link request     taken→yielded mean  201.4 p50  204.8  late 47%
  link response    taken→yielded mean  211.8 p50  213.0  late 47%

## apply-read: 5 rounds, load 1.2–2.0, client p50 221 µs
stage p50: 1 4, 2 0, 3 1, 4 28, 5 178, 1~5 215
  apply_read       requested   50.0  actual mean  151.8 p50  155.6  over 101.8 = dispatch 20.6 + sleep over  60.7 + resume 20.5

## apply-io: 5 rounds, load 1.2–1.9, client p50 279 µs
stage p50: 1 4, 2 0, 3 1, 4 29, 5 230, 1~5 278
  apply_io         requested  100.0  actual mean  204.3 p50  204.8  over 104.3 = dispatch 19.7 + sleep over  62.1 + resume 22.8

## lan: 5 rounds, load 1.3–1.8, client p50 1458 µs
stage p50: 1 6, 2 0, 3 450, 4 577, 5 392, 1~5 1412
  append           requested   20.0  actual mean  119.0 p50  118.8  over  99.0 = dispatch 18.3 + sleep over  60.7 + resume 19.9
  apply_io         requested  100.0  actual mean  206.3 p50  204.8  over 106.3 = dispatch 20.4 + sleep over  64.6 + resume 21.3
  apply_read       requested   50.0  actual mean  172.8 p50  172.0  over 122.8 = dispatch 37.1 + sleep over  64.6 + resume 21.2
  flush            requested  185.2  actual mean  306.5 p50  311.3  over 121.3 = dispatch 23.0 + sleep over  70.2 + resume 28.1
  network_request  requested   98.2  actual mean  211.2 p50  213.0  over 113.0 = dispatch 26.6 + sleep over  64.8 + resume 21.5
  network_response requested   98.2  actual mean  218.6 p50  221.2  over 120.4 = dispatch 26.9 + sleep over  68.8 + resume 24.5
  link request     taken→yielded mean  213.6 p50  213.0  late 0%
  link response    taken→yielded mean  221.1 p50  221.2  late 0%
```
