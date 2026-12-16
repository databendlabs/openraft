#!/bin/bash
# The checks of #2728 that follow run-wake.sh, on an otherwise idle host.
#
# Usage: run-wake-extra.sh <out-dir>
#
#   ttf/       how long a wake takes to reach the full clock: wake_probe on $PROBE_CPU with gaps of
#              300, 1,000 and 5,000 µs, 300 slices of 2 µs, and a line per wake
#   hold/      how long another core keeps the socket's clock up after it stops: a thread on core
#              $NEIGHBOR of the same socket spins 2 ms and stops 0 to 1,600 µs before each wake
#   neighbor/  the same with a 300 µs spin, on $NEIGHBOR and on the probe's sibling thread $SIBLING
#   power/     turbostat's package and DRAM power and package C-state residency over 30 s idle,
#              with every idle state enabled, with C1E and C6 disabled on one core of each socket,
#              on every CPU, and with every state but POLL disabled
set -uo pipefail
out=$1
probe_cpu=${PROBE_CPU:-20}
neighbor=${NEIGHBOR:-25}
sibling=${SIBLING:-84}
mkdir -p "$out/ttf" "$out/hold" "$out/neighbor" "$out/power"
out=$(realpath "$out")

for gap in 300 1000 5000; do
    f=$out/ttf/g$gap
    [ -s "$f.tsv" ] || taskset -c "$probe_cpu" ~/wake_probe "$gap" $((8000000 / (gap + 600))) 2000 300 --log "$f.tsv" >"$f.txt"
    echo "ttf gap $gap: $(head -1 "$f.txt")"
done

for before in 0 25 50 100 200 400 800 1600; do
    f=$out/hold/stop$before.txt
    [ -s "$f" ] || taskset -c "$probe_cpu" ~/wake_probe 5000 400 5000 80 --neighbor "$neighbor" $((2000 + before)) 2000 >"$f"
    echo "cpu $neighbor busy 2 ms, stops $before us before: slice0 p10/p50/p90 $(sed -n 2p "$f" | cut -f2-)"
done

for cpu in "$neighbor" "$sibling"; do
    for before in 0 50 100 150 200 250 300 500 1000; do
        f=$out/neighbor/cpu$cpu-stop$before.txt
        [ -s "$f" ] || taskset -c "$probe_cpu" ~/wake_probe 5000 400 5000 80 --neighbor "$cpu" $((300 + before)) 300 >"$f"
        echo "cpu $cpu busy 300 us, stops $before us before: slice0 p10/p50/p90 $(sed -n 2p "$f" | cut -f2-)"
    done
done

idle_states() {
    local f cpu name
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
# One core of each socket, its last: both threads.
last_cores=$(for node in 0 1; do
    last=$(lscpu -p=CPU,CORE,NODE | grep -v '^#' | awk -F, -v n=$node '$3 == n {c = $1} END {print c}')
    cat "/sys/devices/system/cpu/cpu$last/topology/thread_siblings_list"
done | tr '\n' ',' | sed 's/,$//')
echo "one core per socket: $last_cores" | tee "$out/power/setup.txt"
for variant in base c1-one c1 poll; do
    [ -s "$out/power/$variant.txt" ] && continue
    case $variant in
        c1-one) idle_states 1 "C1E C6" "$last_cores" ;;
        c1) idle_states 1 "C1E C6" "" ;;
        poll) idle_states 1 all "" ;;
    esac
    sleep 5
    sudo turbostat --quiet --interval 30 --num_iterations 1 \
        --show Package,CPU,Busy%,Bzy_MHz,C1%,C1E%,C6%,Pkg%pc2,Pkg%pc6,PkgWatt,RAMWatt \
        --out "$out/power/$variant.txt" >/dev/null 2>&1
    case $variant in
        c1-one) idle_states 0 "C1E C6" "$last_cores" ;;
        c1) idle_states 0 "C1E C6" "" ;;
        poll) idle_states 0 all "" ;;
    esac
    echo "power $variant: $(head -2 "$out/power/$variant.txt" | tail -1)"
done
