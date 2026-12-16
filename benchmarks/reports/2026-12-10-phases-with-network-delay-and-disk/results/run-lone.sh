#!/bin/bash
# Look for where a lone write's extra time goes on bare metal (#2710): the one-client row with
# 100 us of netem and no flush wait, traced, under several variants, and the 16-client row as the
# loaded reference.
#
# Usage: run-lone.sh <out-dir> [rounds]
#
# Each round runs each variant of $VARIANTS once, all of them by default, one client at 200
# writes/s unless noted:
#   base       as run-2648.sh: the three nodes share 22 cores of NUMA node 0, 16 Tokio workers each
#   c16        16 clients at 12,489 writes/s, the paced rate of the grid; its requests may take 20 s,
#              because reading its leader's trace of 600,000 writes can take longer than the 5 s
#              default
#   w1         one Tokio worker per node, --server-workers 1
#   own-cores  each node pinned to its own 7 of those 22 cores
#   poll       every CPU idle state but POLL disabled, so that an idle CPU spins
#   c1         C1E and C6 disabled on every CPU, so that an idle CPU waits in C1 at the deepest
#   no-c1e     C1E disabled on every CPU
#   no-c6      C6 disabled on every CPU
#   c1-nodes   C1E and C6 disabled on the nodes' 22 cores only
#   c1-driver  C1E and C6 disabled on the driver's 10 cores only
#   c1-one     C1E and C6 disabled on one core only, the last of the driver's
#   max-freq   every CPU's lowest allowed frequency raised to its highest, idle states unchanged
#   sched      base, with `perf sched record` over 5 s of the measured window
# With TURBOSTAT=1, turbostat records each CPU's busy time, clock and idle-state residency, and each
# package's power, for 20 s of the measured window. With IDLE_TRACE=1, ftrace records every idle
# entry and exit and every task switch of NUMA node 0's CPUs over the whole run, on the monotonic
# clock: <run>-idle.txt.zst holds the time, s, the state, 4294967295 for an exit, and the CPU of
# each idle event; <run>-switch.txt.zst the time, the CPU and the name of the task switched in. The node binary is ~/openraft's; the driver runs on the other 10 cores
# of NUMA node 0. Each run's report, write_trace.py summary and, for sched, `perf sched latency`
# stay in <out-dir>. A finished run is skipped, so the script can be restarted; each round probes
# netem again, so a restart replaces the earlier rounds' probes.
set -uo pipefail
out=$1
rounds=${2:-2}
read -r -a disks <<<"${NODE_DISKS:-/mnt/nvme0 /mnt/nvme1 /mnt/nvme2}"
PY=${PY:-$(~/.local/bin/uv python find 3.14t)}
warmup=5 seconds=30 drain=5
cd ~/openraft
P=benchmarks/minimal/scripts
B=$PWD/benchmarks/durable/target/release/bench-durable-node
mkdir -p "$out"
out=$(realpath "$out")

# Whole cores of NUMA node 0, both siblings of each: the first 22 for the nodes, the rest for the
# driver; the nodes' 22 split into three sets of 7 for own-cores.
lscpu -p=CPU,CORE,NODE | grep -v '^#' | awk -F, '$3 == 0 {
    cpus[$2] = cpus[$2] (cpus[$2] == "" ? "" : ",") $1; if (!($2 in seen)) {seen[$2] = 1; order[n++] = $2}}
    END {split_at = int((2 * n + 2) / 3); a = ""; b = "";
        for (i = 0; i < n; i++) {if (i < split_at) a = a (a == "" ? "" : ",") cpus[order[i]];
            else b = b (b == "" ? "" : ",") cpus[order[i]]}
        print a; print b
        for (s = 0; s < 3; s++) {c = ""; for (i = s * 7; i < s * 7 + 7; i++) c = c (c == "" ? "" : ",") cpus[order[i]]; print c}}' \
    >"$out/cpu-sets.txt"
{ read -r node_cpus; read -r driver_cpus; read -r set1; read -r set2; read -r set3; } <"$out/cpu-sets.txt"
# ftrace's tracing_cpumask for NUMA node 0, and for every CPU: 32-bit hex words, the highest first.
cpu_mask() {
    lscpu -p=CPU,NODE | grep -v '^#' | python3 -c '
import sys
cpus = [tuple(map(int, l.strip().split(","))) for l in sys.stdin]
bits = sum(1 << c for c, node in cpus if sys.argv[1] == "all" or node == int(sys.argv[1]))
words = [(bits >> (32 * i)) & 0xffffffff for i in range((max(c for c, _ in cpus) + 32) // 32)]
print(",".join(f"{w:08x}" for w in reversed(words)))' "$1"
}
node0_mask=$(cpu_mask 0)
all_mask=$(cpu_mask all)
printf '#!/bin/sh\nexec taskset -c %s %s "$@"\n' "$node_cpus" "$B" >"$out/node-shared"
cat >"$out/node-own" <<EOF
#!/bin/sh
case " \$* " in
    *" --id 1 "*) cpus=$set1 ;;
    *" --id 2 "*) cpus=$set2 ;;
    *) cpus=$set3 ;;
esac
exec taskset -c "\$cpus" $B "\$@"
EOF
chmod +x "$out/node-shared" "$out/node-own"
echo "nodes $node_cpus; driver $driver_cpus; own sets $set1 / $set2 / $set3; binary sha256 $(sha256sum "$B" | cut -d' ' -f1)" |
    tee "$out/pinning.txt"

# Disable, with 1, or enable again, with 0, the idle states named in $2 on the CPUs of the list $3,
# every CPU by default; `all` names every state but POLL.
idle_states() {
    local name cpu
    for f in /sys/devices/system/cpu/cpu*/cpuidle/state*/name; do
        cpu=${f#/sys/devices/system/cpu/cpu}
        cpu=${cpu%%/*}
        [ -n "${3:-}" ] && [[ ",$3," != *",$cpu,"* ]] && continue
        name=$(cat "$f")
        [ "$name" = POLL ] && continue
        if [ "$2" = all ] || [[ " $2 " == *" $name "* ]]; then
            echo "$1" | sudo tee "${f%/name}/disable" >/dev/null
        fi
    done
}
# The idle states each variant disables.
disabled_states() {
    case $1 in
        poll) echo all ;;
        c1 | c1-nodes | c1-driver | c1-one) echo C1E C6 ;;
        no-c1e) echo C1E ;;
        no-c6) echo C6 ;;
    esac
}
# Set every CPU's lowest allowed frequency to its `max` or, again, its `min` frequency.
min_freq() {
    for d in /sys/devices/system/cpu/cpu*/cpufreq; do
        sudo tee "$d/scaling_min_freq" <"$d/cpuinfo_$1_freq" >/dev/null
    done
}

run() {
    local variant=$1 round=$2
    local name=$variant-r$round
    [ -f "$out/$name/report.json" ] && { echo "skip $name"; return; }
    rm -rf "${out:?}/$name"
    local clients=1 rate=200 binary=$out/node-shared
    local extra=()
    case $variant in
        c16) clients=16 rate=12489 extra+=(--request-timeout 20) ;;
        w1) extra+=(--server-workers 1) ;;
        own-cores) binary=$out/node-own ;;
    esac
    local writes=$((rate * (warmup + seconds + drain) * 12 / 10 + 1000))
    local opts=(--clients "$clients" --read-clients 0 --read-rate 0 --write-rate "$rate" --warmup $warmup
        --seconds $seconds --drain $drain --wal-flush-batch-wait-us 0 --write-trace --write-trace-capacity "$writes"
        --history-every 1 --history-capacity "$writes" "${extra[@]}")
    for node in 1 2 3; do
        sudo rm -rf "${disks[$((node - 1))]:?}/$name-n$node"
        opts+=(--node-data-dir "$node=${disks[$((node - 1))]}/$name-n$node")
    done
    local states
    local state_cpus=
    states=$(disabled_states "$variant")
    case $variant in
        c1-nodes) state_cpus=$node_cpus ;;
        c1-driver) state_cpus=$driver_cpus ;;
        c1-one) state_cpus=$(lscpu -p=CPU,CORE | grep -v '^#' | awk -F, -v last="${driver_cpus##*,}" \
            '{core[$1] = $2} END {for (c in core) if (core[c] == core[last]) printf "%s%s", (n++ ? "," : ""), c}') ;;
    esac
    [ -n "$states" ] && idle_states 1 "$states" "$state_cpus"
    [ "$variant" = max-freq ] && min_freq max
    if [ "${TURBOSTAT:-0}" = 1 ]; then
        (sleep $((warmup + 5)) && sudo turbostat --quiet --interval 1 --num_iterations 20 \
            --show Package,CPU,Busy%,Bzy_MHz,C1%,C1E%,C6%,Pkg%pc2,Pkg%pc6,UncMHz,PkgWatt,RAMWatt --out "$out/$name-turbostat.txt" >/dev/null 2>&1) &
    fi
    if [ "$variant" = sched ]; then
        (sleep $((warmup + 10)) && sudo perf sched record -a -o "$out/$name.perf" -- sleep 5 >/dev/null 2>&1) &
    fi
    local T=/sys/kernel/tracing
    if [ "${IDLE_TRACE:-0}" = 1 ]; then
        sudo sh -c "echo 0 > $T/tracing_on; echo > $T/trace; echo mono > $T/trace_clock; echo 16384 > $T/buffer_size_kb"
        sudo sh -c "echo $node0_mask > $T/tracing_cpumask; echo 1 > $T/events/power/cpu_idle/enable"
        sudo sh -c "echo 1 > $T/events/sched/sched_switch/enable; echo 1 > $T/tracing_on"
    fi
    echo "$(date -u +%T) $name"
    taskset -c "$driver_cpus" "$PY" $P/process_profile.py --binary "$binary" "${opts[@]}" --output "$out/$name" \
        >"$out/$name.log" 2>&1 || echo "FAILED $name: $(tail -1 "$out/$name.log")"
    wait
    if [ "${IDLE_TRACE:-0}" = 1 ]; then
        sudo sh -c "echo 0 > $T/tracing_on; echo 0 > $T/events/power/cpu_idle/enable; echo 0 > $T/events/sched/sched_switch/enable"
        sudo cat $T/trace >"$out/$name.trace"
        awk '/cpu_idle:/ {
            t = $0; sub(/.*\] [^ ]* +/, "", t); split(t, a, ":")
            s = $0; sub(/.*state=/, "", s); split(s, b, " ")
            c = $0; sub(/.*cpu_id=/, "", c)
            print a[1], b[1], c}' "$out/$name.trace" | zstd -q -T0 >"$out/$name-idle.txt.zst"
        awk '/sched_switch:/ {
            c = $0; sub(/^[^[]*\[/, "", c); sub(/\].*/, "", c)
            t = $0; sub(/.*\] [^ ]* +/, "", t); split(t, a, ":")
            n = $0; sub(/.*next_comm=/, "", n); sub(/ next_pid=.*/, "", n); gsub(/ /, "_", n)
            print a[1], c + 0, n}' "$out/$name.trace" | zstd -q -T0 >"$out/$name-switch.txt.zst"
        rm -f "$out/$name.trace"
        sudo sh -c "echo > $T/trace; echo 1408 > $T/buffer_size_kb; echo $all_mask > $T/tracing_cpumask"
    fi
    [ -n "$states" ] && idle_states 0 "$states" "$state_cpus"
    [ "$variant" = max-freq ] && min_freq min
    for node in 1 2 3; do sudo rm -rf "${disks[$((node - 1))]:?}/$name-n$node"; done
    if [ "$variant" = sched ] && [ -f "$out/$name.perf" ]; then
        sudo perf sched latency -i "$out/$name.perf" --sort max >"$out/$name-sched-latency.txt" 2>&1
        sudo perf sched timehist -i "$out/$name.perf" -s >"$out/$name-sched-summary.txt" 2>&1
        sudo rm -f "$out/$name.perf"
    fi
    python3 $P/write_trace.py "$out/$name" --json "$out/$name/write-trace-summary.json" >"$out/$name/write-trace.md" 2>&1 ||
        echo "write_trace.py FAILED $name"
    zstd -q --rm -T0 "$out/$name/write-trace.json" 2>/dev/null || gzip "$out/$name/write-trace.json"
}

~/echo_probe 42999 5000 1000 >"$out/echo-d0.txt"
for round in $(seq 1 "$rounds"); do
    ~/netem.sh on 100 >/dev/null
    ~/echo_probe 42999 5000 1000 >"$out/echo-d100-r$round.txt"
    for variant in ${VARIANTS:-base c16 w1 own-cores poll c1 no-c1e no-c6 c1-nodes c1-driver c1-one max-freq sched}; do
        run "$variant" "$round"
    done
    ~/netem.sh off >/dev/null
done
echo "$(date -u +%T) lone done"
