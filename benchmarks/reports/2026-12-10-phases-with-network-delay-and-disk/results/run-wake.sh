#!/bin/bash
# Measure the clock of a CPU just after it wakes from an idle gap, under several idle settings (#2728).
#
# Usage: run-wake.sh <out-dir> [rounds]
#
# For each round, variant of $VARIANTS and gap of $GAPS, µs, runs wake_probe on one CPU of NUMA
# node 0, $PROBE_CPU, with the host otherwise idle: about 5 s of wakes, each followed by 40 slices
# of 5 µs, and turbostat over the same 5 s. The variants:
#   base      every idle state enabled
#   c1        C1E and C6 disabled on every CPU
#   no-c6     C6 disabled on every CPU, so that idle CPUs use C1E
#   c1-one    C1E and C6 disabled on one core of the probe's socket, not the probe's
#   c1-other  C1E and C6 disabled on one core of the other socket
#   epb0      IA32_ENERGY_PERF_BIAS set to 0, performance, on every CPU, from its value at the start
#   spin      base, with the probe busy-waiting the gap instead of sleeping
set -uo pipefail
out=$1
rounds=${2:-2}
probe_cpu=${PROBE_CPU:-20}
read -r -a gaps <<<"${GAPS:-100 300 1000 2000 5000 10000}"
mkdir -p "$out"
out=$(realpath "$out")
sudo modprobe msr

# Both threads of a core: the core of CPU $1.
siblings() { cat "/sys/devices/system/cpu/cpu$1/topology/thread_siblings_list"; }
# The last core of NUMA node 0 and the last of node 1, by their first CPU.
node0_last=$(lscpu -p=CPU,CORE,NODE | grep -v '^#' | awk -F, '$3 == 0 {c = $1} END {print c}')
node1_last=$(lscpu -p=CPU,CORE,NODE | grep -v '^#' | awk -F, '$3 == 1 {c = $1} END {print c}')
one_same=$(siblings "$node0_last")
one_other=$(siblings "$node1_last")
epb=$(sudo rdmsr -p 0 -0 0x1B0)
echo "probe cpu $probe_cpu ($(siblings "$probe_cpu")); c1-one $one_same; c1-other $one_other; EPB at start 0x$epb" |
    tee "$out/setup.txt"

# Disable, with 1, or enable again, with 0, the idle states named in $2 on the CPUs of the list $3,
# every CPU when $3 is empty.
idle_states() {
    local f cpu name
    for f in /sys/devices/system/cpu/cpu*/cpuidle/state*/name; do
        cpu=${f#/sys/devices/system/cpu/cpu}
        cpu=${cpu%%/*}
        [ -n "${3:-}" ] && [[ ",$3," != *",$cpu,"* ]] && continue
        name=$(cat "$f")
        [[ " $2 " == *" $name "* ]] && echo "$1" | sudo tee "${f%/name}/disable" >/dev/null
    done
}

# A CPU list such as 63,127 or 0-3 as the comma list idle_states takes.
expand() { echo "$1" | tr ',' '\n' | awk -F- '{if (NF == 2) for (i = $1; i <= $2; i++) print i; else print $1}' | paste -sd,; }

setup() {
    case $1 in
        c1) idle_states 1 "C1E C6" "" ;;
        no-c6) idle_states 1 "C6" "" ;;
        c1-one) idle_states 1 "C1E C6" "$(expand "$one_same")" ;;
        c1-other) idle_states 1 "C1E C6" "$(expand "$one_other")" ;;
        epb0) sudo wrmsr -a 0x1B0 0 ;;
    esac
}
teardown() {
    case $1 in
        c1) idle_states 0 "C1E C6" "" ;;
        no-c6) idle_states 0 "C6" "" ;;
        c1-one) idle_states 0 "C1E C6" "$(expand "$one_same")" ;;
        c1-other) idle_states 0 "C1E C6" "$(expand "$one_other")" ;;
        epb0) sudo wrmsr -a 0x1B0 "0x$epb" ;;
    esac
}

for round in $(seq 1 "$rounds"); do
    for variant in ${VARIANTS:-base c1 no-c6 c1-one c1-other epb0 spin}; do
        setup "$variant"
        sleep 1
        for gap in "${gaps[@]}"; do
            name=$variant-g$gap-r$round
            [ -s "$out/$name.txt" ] && continue
            wakes=$((5000000 / (gap + 200)))
            [ "$wakes" -lt 200 ] && wakes=200
            flag=
            [ "$variant" = spin ] && flag=--spin
            sudo turbostat --quiet --interval 5 --num_iterations 1 --cpu "$probe_cpu" \
                --show CPU,Busy%,Bzy_MHz,C1%,C1E%,C6%,PkgWatt,CorWatt,RAMWatt --out "$out/$name-turbostat.txt" \
                >/dev/null 2>&1 &
            taskset -c "$probe_cpu" ~/wake_probe "$gap" "$wakes" 5000 40 $flag >"$out/$name.txt"
            wait
            echo "$(date -u +%T) $name $(head -1 "$out/$name.txt" | cut -d' ' -f6-) slice0 $(sed -n 2p "$out/$name.txt" | cut -f3)"
        done
        teardown "$variant"
    done
done
echo "$(date -u +%T) wake done"
