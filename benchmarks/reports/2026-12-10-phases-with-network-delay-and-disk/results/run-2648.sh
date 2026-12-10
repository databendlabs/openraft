#!/bin/bash
# Run #2648's grid on the benchmark host: 2 netem delays x flush wait {0, raft-log's default} x
# {1, 16, 256} clients x ROUNDS rounds, each traced and untraced, round by round.
#
# Usage: run-2648.sh <out-dir> <rates-file> [rounds]
#
# <rates-file> holds lines `<delay_us> <wait> <clients> <writes/s>`, wait `0` or `default`: the
# paced rate of each row; the 1-client rows run at 200 writes/s. Node N keeps its log on
# $NODE_DISKS's Nth directory, by default /mnt/nvme0 to /mnt/nvme2; $SECONDS_1 and $SECONDS_N set
# the measured seconds of the 1-client rows and the others, traced; untraced rows run
# $SECONDS_UNTRACED, 30 s by default. $PY is the driver's Python, by default the free-threaded
# 3.14t that uv installed: the stock one caps the driver at about 3,900 writes/s.
# Unless $PIN is 0, the nodes run on the first two thirds of NUMA node 0's cores and the driver on
# the rest, both siblings of each core, so that the driver's CPU does not compete with the nodes'.
# Each run's report.json, its write_trace.py summary and log stay in <out-dir>; the raw trace is
# compressed. A finished run is skipped, so the script can be restarted.
set -uo pipefail
out=$1
rates=$2
rounds=${3:-3}
read -r -a disks <<<"${NODE_DISKS:-/mnt/nvme0 /mnt/nvme1 /mnt/nvme2}"
seconds_1=${SECONDS_1:-30}
seconds_n=${SECONDS_N:-10}
seconds_untraced=${SECONDS_UNTRACED:-30}
PY=${PY:-$(~/.local/bin/uv python find 3.14t)}
warmup=5
drain=5
cd ~/openraft
P=benchmarks/minimal/scripts
B=$PWD/benchmarks/durable/target/release/bench-durable-node
mkdir -p "$out"
out=$(realpath "$out")

# CPU lists of whole cores of NUMA node 0: the first two thirds for the nodes, the rest for the
# driver.
cpu_sets() {
    lscpu -p=CPU,CORE,NODE | grep -v '^#' | awk -F, '$3 == 0 {cpus[$2] = cpus[$2] (cpus[$2] == "" ? "" : ",") $1;
        if (!($2 in seen)) {seen[$2] = 1; order[n++] = $2}}
        END {split_at = int((2 * n + 2) / 3); a = ""; b = "";
            for (i = 0; i < n; i++) {if (i < split_at) a = a (a == "" ? "" : ",") cpus[order[i]];
                else b = b (b == "" ? "" : ",") cpus[order[i]]}
            print a; print b}'
}
driver=()
binary=$B
if [ "${PIN:-1}" != 0 ]; then
    { read -r node_cpus; read -r driver_cpus; } < <(cpu_sets)
    [ -n "$driver_cpus" ] || { echo "NUMA node 0 has too few cores to pin" >&2; exit 1; }
    # The nodes start through this wrapper; exec keeps the PID that process_profile.py watches.
    binary=$out/bench-durable-node-pinned
    printf '#!/bin/sh\nexec taskset -c %s %s "$@"\n' "$node_cpus" "$B" >"$binary"
    chmod +x "$binary"
    driver=(taskset -c "$driver_cpus")
    printf 'nodes: %s\ndriver: %s\nnode binary sha256: %s\n' "$node_cpus" "$driver_cpus" \
        "$(sha256sum "$B" | cut -d' ' -f1)" | tee "$out/pinning.txt"
fi

rate_of() {
    if [ "$3" = 1 ]; then echo 200; return; fi
    awk -v d="$1" -v w="$2" -v c="$3" '$1 == d && $2 == w && $3 == c {print $4}' "$rates"
}

run() {
    local delay=$1 wait=$2 clients=$3 round=$4 traced=$5
    local name=d$delay-w$wait-c$clients-r$round$([ "$traced" = 1 ] && echo -trace)
    [ -f "$out/$name/report.json" ] && { echo "skip $name"; return; }
    rm -rf "${out:?}/$name"
    local rate seconds
    rate=$(rate_of "$delay" "$wait" "$clients")
    [ -n "$rate" ] || { echo "no rate for $name" >&2; return 1; }
    seconds=$seconds_untraced
    local opts=(--clients "$clients" --read-clients 0 --read-rate 0 --write-rate "$rate" --warmup $warmup --drain $drain)
    [ "$wait" = 0 ] && opts+=(--wal-flush-batch-wait-us 0)
    if [ "$traced" = 1 ]; then
        seconds=$([ "$clients" = 1 ] && echo "$seconds_1" || echo "$seconds_n")
        local writes=$((rate * (warmup + seconds + drain) * 12 / 10 + 1000))
        opts+=(--write-trace --write-trace-capacity "$writes" --history-every 1 --history-capacity "$writes")
    fi
    opts+=(--seconds "$seconds")
    for node in 1 2 3; do
        sudo rm -rf "${disks[$((node - 1))]:?}/$name-n$node"
        opts+=(--node-data-dir "$node=${disks[$((node - 1))]}/$name-n$node")
    done
    echo "$(date -u +%T) $name rate $rate seconds $seconds"
    if ! "${driver[@]}" "$PY" $P/process_profile.py --binary "$binary" "${opts[@]}" --output "$out/$name" >"$out/$name.log" 2>&1; then
        echo "FAILED $name: $(tail -1 "$out/$name.log")"
        return 0
    fi
    if [ "$traced" = 1 ]; then
        python3 $P/write_trace.py "$out/$name" --json "$out/$name/write-trace-summary.json" >"$out/$name/write-trace.md" 2>&1 ||
            echo "write_trace.py FAILED $name: $(tail -1 "$out/$name/write-trace.md")"
        zstd -q --rm -T0 "$out/$name/write-trace.json" 2>/dev/null || gzip "$out/$name/write-trace.json"
    fi
    for node in 1 2 3; do sudo rm -rf "${disks[$((node - 1))]:?}/$name-n$node"; done
    python3 - "$out/$name/report.json" <<'EOF'
import json, sys
w = json.load(open(sys.argv[1]))["workload"]["write"]
print(f'  {w["operations_per_second"]:.0f} w/s  p50 {w["latency"]["p50_ns"] / 1000:.0f} us  p99 {w["latency"]["p99_ns"] / 1000:.0f} us  {w["outcomes"]}')
EOF
}

for round in $(seq 1 "$rounds"); do
    for delay in 100 500; do
        ~/netem.sh on "$delay" >/dev/null
        ~/echo_probe 42999 5000 1000 >"$out/echo-d$delay-r$round.txt"
        cat "$out/echo-d$delay-r$round.txt"
        for wait in 0 default; do
            for clients in 1 16 256; do
                run "$delay" "$wait" "$clients" "$round" 1
                run "$delay" "$wait" "$clients" "$round" 0
            done
        done
        ~/netem.sh off >/dev/null
    done
done
~/echo_probe 42999 5000 1000 >"$out/echo-d0.txt"
cat "$out/echo-d0.txt"
echo "$(date -u +%T) grid done"
