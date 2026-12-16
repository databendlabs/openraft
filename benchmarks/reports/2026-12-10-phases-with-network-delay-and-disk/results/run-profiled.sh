#!/bin/bash
# Run one step of calibrate-limit.sh's search and profile one process during its measured window
# (#2730, #2731): the leader, a follower, or bench-durable-load.
#
# Usage: run-profiled.sh <out-dir> <binary-name> <delay> <wait> <clients> <offered> <threads> <target> [perf]
#
# <binary-name> is a `name=path` of $BINARIES, as in calibrate-limit.sh; <wait> is 0 or default;
# <threads> is bench-durable-load's Tokio workers, or `default` for its CPUs; <target> is leader,
# follower or load. The run lasts $MEASURE seconds, 20 by default, after a 3 s warmup. From 2 s
# into the measured window, for 10 s, the threads of the leader and of bench-durable-load are
# sampled at both ends from /proc/PID/task/*: comm, utime and stime, schedstat's run and run-queue
# time, and the context switches, into <name>-{leader,load}-{0,1}.txt; `perf stat` counts the
# target's context switches, migrations and
# syscalls into <name>-perfstat.txt. With [perf] 1, `perf record` samples it at 999 Hz with LBR call
# stacks and `perf report` keeps the top symbols, per thread name and overall, in <name>-perf.txt.
# Pinning and disks are as in calibrate-limit.sh.
set -uo pipefail
out=$(realpath -m "$1") pair=$2 delay=$3 wait=$4 clients=$5 offered=$6 threads=$7 target=$8 perf=${9:-0}
read -r -a disks <<<"${NODE_DISKS:-/mnt/nvme0 /mnt/nvme1 /mnt/nvme2}"
measure=${MEASURE:-20}
ulimit -n "${NOFILE:-65536}" || exit 1
cd ~/openraft
P=benchmarks/minimal/scripts
PY=${PY:-$(~/.local/bin/uv python find 3.14t)}
mkdir -p "$out"
{ read -r node_cpus; read -r driver_cpus; } < <(lscpu -p=CPU,CORE,NODE | grep -v '^#' | awk -F, '$3 == 0 {
    cpus[$2] = cpus[$2] (cpus[$2] == "" ? "" : ",") $1; if (!($2 in seen)) {seen[$2] = 1; order[n++] = $2}}
    END {split_at = int((2 * n + 2) / 3); a = ""; b = "";
        for (i = 0; i < n; i++) {if (i < split_at) a = a (a == "" ? "" : ",") cpus[order[i]];
            else b = b (b == "" ? "" : ",") cpus[order[i]]}
        print a; print b}')
bin=${pair%%=*}
printf '#!/bin/sh\nexec taskset -c %s %s "$@"\n' "$node_cpus" "${pair#*=}" >"$out/node-$bin"
chmod +x "$out/node-$bin"
name=d$delay-w$wait-c$clients-$bin-o$offered-t$threads-$target
[ -f "$out/$name/report.json" ] && { echo "skip $name"; exit 0; }
rm -rf "${out:?}/$name"
opts=(--load-generator rust --clients "$clients" --read-clients 0 --read-rate 0 --write-rate "$offered"
    --seconds "$measure" --warmup 3 --drain 5)
[ "$threads" = default ] || opts+=(--load-threads "$threads")
# EXTRA_OPTS adds driver options, such as --history-every 8; KEEP_HISTORY=1 keeps history.jsonl.
read -r -a extra <<<"${EXTRA_OPTS:-}"
opts+=("${extra[@]}")
[ "$wait" = 0 ] && opts+=(--wal-flush-batch-wait-us 0)
for node in 1 2 3; do
    sudo rm -rf "${disks[$((node - 1))]:?}/prof-n$node"
    opts+=(--node-data-dir "$node=${disks[$((node - 1))]}/prof-n$node")
done
~/netem.sh on "$delay" >/dev/null
taskset -c "$driver_cpus" "$PY" $P/process_profile.py --binary "$out/node-$bin" "${opts[@]}" --output "$out/$name" \
    >"$out/$name.log" 2>&1 &
driver=$!

# bench-durable-load starts once the cluster is up; its command line names the leader.
load=
for _ in $(seq 1 600); do
    load=$(pgrep -f -n "bench-durable-load .*--run-id") && break
    sleep 0.1
done
leader=$(tr '\0' ' ' </proc/"$load"/cmdline | sed -n 's/.*--leader-id \([0-9]*\).*/\1/p')
follower=$(( leader % 3 + 1 ))
leader_pid=$(pgrep -f -n -- "--id $leader --api-addr")
case $target in
    leader) pid=$leader_pid ;;
    follower) pid=$(pgrep -f -n -- "--id $follower --api-addr") ;;
    load) pid=$load ;;
esac
echo "$(date -u +%T) $name: leader $leader, $target pid $pid" | tee "$out/$name-pids.txt"
snapshot() {
    for t in /proc/"$2"/task/*; do
        printf '%s\t%s\t%s\t%s\t%s\n' "$(cat "$t/comm")" "$(cut -d' ' -f14,15 "$t/stat" 2>/dev/null)" \
            "$(cat "$t/schedstat" 2>/dev/null)" "$(awk '/ctxt_switches/ {printf "%s ", $2}' "$t/status" 2>/dev/null)" \
            "$(cat /proc/uptime | cut -d' ' -f1)"
    done >"$1"
}
sleep 5
snapshot "$out/$name-leader-0.txt" "$leader_pid"
snapshot "$out/$name-load-0.txt" "$load"
sudo perf stat -e context-switches,cpu-migrations,raw_syscalls:sys_enter -p "$pid" -o "$out/$name-perfstat.txt" -- sleep 10 &
stat=$!
if [ "$perf" = 1 ]; then
    sudo perf record -q -F 999 --call-graph lbr -p "$pid" -o "$out/$name.perf" -- sleep 10 >/dev/null 2>&1
else
    sleep 10
fi
snapshot "$out/$name-leader-1.txt" "$leader_pid"
snapshot "$out/$name-load-1.txt" "$load"
wait "$stat"
wait "$driver" || echo "FAILED $name: $(tail -1 "$out/$name.log")"
~/netem.sh off >/dev/null
[ "${KEEP_HISTORY:-0}" = 1 ] || rm -f "$out/$name/history.jsonl" "$out/$name/load.json"
for node in 1 2 3; do sudo rm -rf "${disks[$((node - 1))]:?}/prof-n$node"; done
if [ "$perf" = 1 ] && [ -f "$out/$name.perf" ]; then
    {
        echo "== by thread name"
        sudo perf report -i "$out/$name.perf" --no-children --sort comm --stdio 2>/dev/null | grep -v '^#' | grep -v '^$' | head -30
        echo "== by symbol"
        sudo perf report -i "$out/$name.perf" --no-children --sort sym --stdio -g none 2>/dev/null | grep -v '^#' | grep -v '^$' | head -60
        echo "== by thread name and symbol"
        sudo perf report -i "$out/$name.perf" --no-children --sort comm,sym --stdio -g none 2>/dev/null | grep -v '^#' | grep -v '^$' | head -80
        echo "== callers, top symbols"
        sudo perf report -i "$out/$name.perf" --children --sort sym --stdio -g caller,0.5,callee --percent-limit 3 2>/dev/null | grep -v '^#' | grep -v '^$' | head -200
    } >"$out/$name-perf.txt"
    # Every symbol's self time, with its shared object, for analyze_load_cpu.py.
    sudo perf report -i "$out/$name.perf" --no-children --sort dso,sym --stdio -g none 2>/dev/null |
        grep -v '^#' | grep -v '^$' >"$out/$name-symbols.txt"
    sudo rm -f "$out/$name.perf"
fi
echo "$(date -u +%T) $name done"
