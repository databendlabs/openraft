#!/bin/bash
# Run the 16-client rows of the #2648 report with the streaming transport capped at 2, 4 and 64
# AppendEntries requests in flight per follower, interleaved.
#
# Usage: run-cap.sh <out-dir> [rounds]
#
# For each round, netem delay (100, 500 us) and flush wait of $WAITS, µs, 0 and 200 by default,
# runs the row with each cap of $CAPS, traced and untraced, with the node binary $BINARY. Every wait
# of a delay takes the paced rate of its no-wait row in the #2648 report, so that the rows of a
# delay compare at one load. A traced run's requests may take 20 s, because reading a leader's
# trace of several hundred thousand writes can take longer than the 5 s default.
# Pinning, disks and the driver are as in run-2648.sh. A finished run is skipped, so the script can
# be restarted.
set -uo pipefail
out=$1
rounds=${2:-3}
read -r -a disks <<<"${NODE_DISKS:-/mnt/nvme0 /mnt/nvme1 /mnt/nvme2}"
read -r -a caps <<<"${CAPS:-2 4 64}"
read -r -a waits <<<"${WAITS:-0 200}"
binary=${BINARY:-$HOME/bin/cap}
PY=${PY:-$(~/.local/bin/uv python find 3.14t)}
warmup=5
drain=5
cd ~/openraft
P=benchmarks/minimal/scripts
mkdir -p "$out"
out=$(realpath "$out")

{ read -r node_cpus; read -r driver_cpus; } < <(lscpu -p=CPU,CORE,NODE | grep -v '^#' | awk -F, '$3 == 0 {
    cpus[$2] = cpus[$2] (cpus[$2] == "" ? "" : ",") $1; if (!($2 in seen)) {seen[$2] = 1; order[n++] = $2}}
    END {split_at = int((2 * n + 2) / 3); a = ""; b = "";
        for (i = 0; i < n; i++) {if (i < split_at) a = a (a == "" ? "" : ",") cpus[order[i]];
            else b = b (b == "" ? "" : ",") cpus[order[i]]}
        print a; print b}')
driver=(taskset -c "$driver_cpus")
printf '#!/bin/sh\nexec taskset -c %s %s "$@"\n' "$node_cpus" "$binary" >"$out/node"
chmod +x "$out/node"
echo "node: $binary sha256 $(sha256sum "$binary" | cut -d' ' -f1)" | tee -a "$out/binaries.txt"
echo "nodes: $node_cpus; driver: $driver_cpus" | tee "$out/pinning.txt"

# The paced 16-client rates of the #2648 report without a flush wait.
rate_of() {
    case "$1" in
        100) echo 12489 ;; 500) echo 5064 ;;
    esac
}

run() {
    local delay=$1 wait=$2 cap=$3 round=$4 traced=$5
    local name=d$delay-w$wait-cap$cap-r$round$([ "$traced" = 1 ] && echo -trace)
    [ -f "$out/$name/report.json" ] && { echo "skip $name"; return; }
    rm -rf "${out:?}/$name"
    local rate seconds=30
    rate=$(rate_of "$delay")
    local opts=(--clients 16 --read-clients 0 --read-rate 0 --write-rate "$rate" --warmup $warmup --drain $drain
        --wal-flush-batch-wait-us "$wait" --append-max-in-flight "$cap")
    if [ "$traced" = 1 ]; then
        seconds=10
        local writes=$((rate * (warmup + seconds + drain) * 12 / 10 + 1000))
        opts+=(--write-trace --write-trace-capacity "$writes" --history-every 1 --history-capacity "$writes"
            --request-timeout 20)
    fi
    opts+=(--seconds "$seconds")
    for node in 1 2 3; do
        sudo rm -rf "${disks[$((node - 1))]:?}/$name-n$node"
        opts+=(--node-data-dir "$node=${disks[$((node - 1))]}/$name-n$node")
    done
    echo "$(date -u +%T) $name rate $rate"
    if ! "${driver[@]}" "$PY" $P/process_profile.py --binary "$out/node" "${opts[@]}" --output "$out/$name" >"$out/$name.log" 2>&1; then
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
        for wait in "${waits[@]}"; do
            for cap in "${caps[@]}"; do
                run "$delay" "$wait" "$cap" "$round" 1
                run "$delay" "$wait" "$cap" "$round" 0
            done
        done
        ~/netem.sh off >/dev/null
    done
done
# The probe without netem, from which analyze_2648.py computes what netem adds.
~/echo_probe 42999 5000 1000 >"$out/echo-d0.txt"
cat "$out/echo-d0.txt"
echo "$(date -u +%T) grid done"
