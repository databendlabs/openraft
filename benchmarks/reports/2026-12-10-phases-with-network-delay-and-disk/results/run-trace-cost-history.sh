#!/bin/bash
# What keeping every write's history costs the driver on macOS, against what the nodes' write
# trace adds to it.
#
#   run-trace-cost-history.sh OUT_DIR BINARY_DIR ROUNDS CLIENTS RATE GENERATOR
#
# Variants, rotated per round, every node's data on /Volumes/orb-ram, flush wait 0:
#   h128   untraced, the default history sampling, one write in 128
#   h1     untraced, every write's history, as the bare-metal traced rows kept
#   t1     traced, every write's history: the bare-metal traced rows
set -u
out=$1 bin=$2 rounds=$3 clients=$4 rate=$5 generator=$6
P=$(cd "$(dirname "$0")/../../../.." && pwd)/benchmarks/minimal/scripts
ram=/Volumes/orb-ram
warmup=2 seconds=10 drain=3
writes=$((rate * (warmup + seconds + drain) * 12 / 10 + 1000))
mkdir -p "$out"

run() {
    local name=$1 variant=$2
    [ -f "$out/$name/report.json" ] && { echo "skip $name"; return; }
    rm -r -f "${out:?}/$name"
    local opts=(--load-generator "$generator" --clients "$clients" --read-clients 0 --read-rate 0
        --write-rate "$rate" --queue-capacity 8192 --warmup $warmup --seconds $seconds --drain $drain
        --wal-flush-batch-wait-us 0)
    [ "$generator" = rust ] && opts+=(--load-binary "$bin/bench-durable-load" --load-threads 3)
    case $variant in
        h1) opts+=(--history-every 1 --history-capacity "$writes") ;;
        t1) opts+=(--history-every 1 --history-capacity "$writes" --write-trace --write-trace-capacity "$writes") ;;
    esac
    for node in 1 2 3; do
        rm -r -f "${ram:?}/$name-n$node"
        opts+=(--node-data-dir "$node=$ram/$name-n$node")
    done
    echo "$(date +%T) $name"
    if ! python3 $P/process_profile.py --binary "$bin/bench-durable-node" "${opts[@]}" --output "$out/$name" \
        >"$out/$name.log" 2>&1; then
        echo "FAILED $name: $(tail -1 "$out/$name.log")"
    fi
    rm -r -f "$ram/$name-n1" "$ram/$name-n2" "$ram/$name-n3"
    rm -f "$out/$name/write-trace.json" "$out/$name/history.jsonl"
}

variants=(h128 h1 t1)
for round in $(seq 1 "$rounds"); do
    for k in 0 1 2; do
        variant=${variants[$(((round + k) % 3))]}
        run "$generator-c$clients-r$round-$variant" "$variant"
    done
done
