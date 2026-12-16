#!/bin/bash
# Record every idle entry and exit of the CPUs of the probe's NUMA node while wake_probe runs on one
# of them, into the ftrace ring buffer on the monotonic clock, read only after the run (#2728).
#
# Usage: run-idle-trace.sh <out-dir> [probe_cpu] [gap_us] [wakes]
#
# Writes wakes-cpu<cpu>-g<gap>.tsv, wake_probe's line per wake, and idle-cpu<cpu>-g<gap>.txt, one
# line per idle event: the time, s, the state, 4294967295 for an exit, and the CPU.
set -euo pipefail
out=$1 cpu=${2:-20} gap=${3:-5000} wakes=${4:-1500}
mkdir -p "$out"
T=/sys/kernel/tracing
node=$(lscpu -p=CPU,NODE | grep -v '^#' | awk -F, -v c="$cpu" '$1 == c {print $2}')
# tracing_cpumask: 32-bit hex words, the highest CPUs first.
mask=$(lscpu -p=CPU,NODE | grep -v '^#' | python3 -c '
import sys
node, cpus, n = sys.argv[1], [], 0
for line in sys.stdin:
    c, cpu_node = line.strip().split(",")
    n = max(n, int(c) + 1)
    if cpu_node == node:
        cpus.append(int(c))
bits = sum(1 << c for c in cpus)
words = [(bits >> (32 * i)) & 0xffffffff for i in range((n + 31) // 32)]
print(",".join(f"{w:08x}" for w in reversed(words)))' "$node")
full=$(echo "$mask" | sed 's/[0-9a-f]\{8\}/ffffffff/g')
sudo sh -c "echo 0 > $T/tracing_on; echo > $T/trace; echo mono > $T/trace_clock; echo 16384 > $T/buffer_size_kb"
sudo sh -c "echo $mask > $T/tracing_cpumask; echo 1 > $T/events/power/cpu_idle/enable; echo 1 > $T/tracing_on"
taskset -c "$cpu" ~/wake_probe "$gap" "$wakes" 2000 300 --log "$out/wakes-cpu$cpu-g$gap.tsv" >"$out/probe-cpu$cpu-g$gap.txt"
sudo sh -c "echo 0 > $T/tracing_on; echo 0 > $T/events/power/cpu_idle/enable"
sudo cat $T/trace | awk '/cpu_idle:/ {
    t = $0; sub(/.*\] [^ ]* +/, "", t); split(t, a, ":")
    s = $0; sub(/.*state=/, "", s); split(s, b, " ")
    c = $0; sub(/.*cpu_id=/, "", c)
    print a[1], b[1], c}' >"$out/idle-cpu$cpu-g$gap.txt"
sudo sh -c "echo > $T/trace; echo 1408 > $T/buffer_size_kb; echo $full > $T/tracing_cpumask"
echo "node $node mask $mask: $(wc -l <"$out/idle-cpu$cpu-g$gap.txt") idle events"
