#!/bin/bash
# Rerun #2648's rows with the sequential and the streaming transport, interleaved.
#
# Usage: run-stream.sh <out-dir> [rounds]
#
# For each round, netem delay (100, 500 us), flush wait (0, raft-log's default) and client count
# of $CLIENTS, 16 by default, runs the row with each node binary of $BINARIES, `name=path` pairs,
# traced and untraced, at the paced rate of the #2648 report. The client counts of $RUST_CLIENTS,
# 256 by default, send their writes from bench-durable-load (`--load-generator rust`), so that the
# driver does not limit them. Pinning, disks and the driver are as in run-2648.sh. A finished run
# is skipped, so the script can be restarted. After the grid, write_trace.py summarizes the traced
# runs, 16 at a time.
set -uo pipefail
out=$1
rounds=${2:-3}
read -r -a disks <<<"${NODE_DISKS:-/mnt/nvme0 /mnt/nvme1 /mnt/nvme2}"
read -r -a binaries <<<"${BINARIES:-seq=$HOME/bin/seq stream=$HOME/bin/stream}"
read -r -a client_counts <<<"${CLIENTS:-16}"
rust_clients=" ${RUST_CLIENTS:-256} "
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
for pair in "${binaries[@]}"; do
    name=${pair%%=*}
    printf '#!/bin/sh\nexec taskset -c %s %s "$@"\n' "$node_cpus" "${pair#*=}" >"$out/node-$name"
    chmod +x "$out/node-$name"
    echo "$name: ${pair#*=} sha256 $(sha256sum "${pair#*=}" | cut -d' ' -f1)" | tee -a "$out/binaries.txt"
done
echo "nodes: $node_cpus; driver: $driver_cpus" | tee "$out/pinning.txt"

# The paced rates of the #2648 report; one client writes 200 times a second.
rate_of() {
    case "$1-$2-$3" in
        *-*-1) echo 200 ;;
        100-0-16) echo 12489 ;; 100-default-16) echo 3880 ;; 500-0-16) echo 5064 ;; 500-default-16) echo 2792 ;;
        100-0-256) echo 21728 ;; 100-default-256) echo 21064 ;; 500-0-256) echo 21331 ;; 500-default-256) echo 20143 ;;
    esac
}

run() {
    local delay=$1 wait=$2 clients=$3 bin=$4 round=$5 traced=$6
    local name=d$delay-w$wait-c$clients-$bin-r$round$([ "$traced" = 1 ] && echo -trace)
    [ -f "$out/$name/report.json" ] && { echo "skip $name"; return; }
    rm -rf "${out:?}/$name"
    local rate seconds=30
    rate=$(rate_of "$delay" "$wait" "$clients")
    [ -n "$rate" ] || { echo "no rate for $name" >&2; return 1; }
    local opts=(--clients "$clients" --read-clients 0 --read-rate 0 --write-rate "$rate" --warmup $warmup --drain $drain)
    [ "$wait" = 0 ] && opts+=(--wal-flush-batch-wait-us 0)
    [[ $rust_clients == *" $clients "* ]] && opts+=(--load-generator rust)
    if [ "$traced" = 1 ]; then
        # One client gets as many traced writes as the #2648 grid gave it.
        seconds=$([ "$clients" = 1 ] && echo 30 || echo 10)
        local writes=$((rate * (warmup + seconds + drain) * 12 / 10 + 1000))
        opts+=(--write-trace --write-trace-capacity "$writes" --history-every 1 --history-capacity "$writes")
    fi
    opts+=(--seconds "$seconds")
    for node in 1 2 3; do
        sudo rm -rf "${disks[$((node - 1))]:?}/$name-n$node"
        opts+=(--node-data-dir "$node=${disks[$((node - 1))]}/$name-n$node")
    done
    echo "$(date -u +%T) $name rate $rate"
    if ! "${driver[@]}" "$PY" $P/process_profile.py --binary "$out/node-$bin" "${opts[@]}" --output "$out/$name" >"$out/$name.log" 2>&1; then
        echo "FAILED $name: $(tail -1 "$out/$name.log")"
        return 0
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
            for clients in "${client_counts[@]}"; do
                for pair in "${binaries[@]}"; do
                    run "$delay" "$wait" "$clients" "${pair%%=*}" "$round" 1
                    run "$delay" "$wait" "$clients" "${pair%%=*}" "$round" 0
                done
            done
        done
        ~/netem.sh off >/dev/null
    done
done
echo "$(date -u +%T) grid done"

# Summarize each traced run that has no summary yet, then compress its raw trace.
summarize() {
    python3 "$P/write_trace.py" "$1" --json "$1/write-trace-summary.json" >"$1/write-trace.md" 2>&1 ||
        echo "write_trace.py FAILED $1: $(tail -1 "$1/write-trace.md")"
    zstd -q --rm "$1/write-trace.json" 2>/dev/null || gzip "$1/write-trace.json"
}
export -f summarize
export P
for dir in "$out"/*-trace; do
    [ -f "$dir/report.json" ] && [ ! -f "$dir/write-trace-summary.json" ] && echo "$dir"
done | xargs -r -P 16 -I{} bash -c 'summarize "$1"' _ {}
echo "$(date -u +%T) summaries done"
