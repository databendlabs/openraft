#!/bin/bash
# What the write trace costs the WAL nodes on macOS: traced against untraced, with the Rust load
# generator, the flush wait at 0 and every node's data on the RAM disk /Volumes/orb-ram.
#
#   run-trace-cost-rust.sh OUT_DIR BINARY_DIR ROUNDS CLIENTS RATE [EXTRA_OPTS...]
#
# BINARY_DIR holds bench-durable-node and bench-durable-load. Each round runs the row untraced
# and traced, in alternating order; FIRST_ROUND=N adds rounds N to ROUNDS to an earlier OUT_DIR.
set -u
out=$1 bin=$2 rounds=$3 clients=$4 rate=$5; shift 5
extra=("$@")
P=$(cd "$(dirname "$0")/../../../.." && pwd)/benchmarks/minimal/scripts
ram=/Volumes/orb-ram
warmup=2 seconds=10 drain=3
mkdir -p "$out"

run() {
    local name=$1 traced=$2
    [ -f "$out/$name/report.json" ] && { echo "skip $name"; return; }
    rm -r -f "${out:?}/$name"
    local opts=(--load-generator rust --load-binary "$bin/bench-durable-load" --load-threads 3
        --clients "$clients" --read-clients 0 --read-rate 0 --write-rate "$rate" --queue-capacity 8192
        --warmup $warmup --seconds $seconds --drain $drain --wal-flush-batch-wait-us 0 ${extra[@]+"${extra[@]}"})
    if [ "$traced" = 1 ]; then
        local writes=$((rate * (warmup + seconds + drain) * 12 / 10 + 1000))
        opts+=(--write-trace --write-trace-capacity "$writes")
    fi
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
    rm -f "$out/$name/write-trace.json"
}

for round in $(seq "${FIRST_ROUND:-1}" "$rounds"); do
    if [ $((round % 2)) = 1 ]; then order="0 1"; else order="1 0"; fi
    for traced in $order; do
        run "rust-c$clients-r$round-$([ "$traced" = 1 ] && echo t128 || echo h128)" "$traced"
    done
done
