#!/bin/bash
# Find the WAL cluster's own saturated write rate, with bench-durable-load sending the writes so
# that the driver is not the limit (#2709).
#
# Usage: calibrate-limit.sh <out-dir>
#
# For each netem delay of $DELAYS (100 and 500 us) x flush wait of $WAITS (0 and raft-log's
# default) x client count of $CLIENTS (256 and 1024) x node binary of $BINARIES (`name=path`
# pairs, as in run-stream.sh), bench-durable-load offers the rates of $OFFERED for 8 s each until
# a step falls short: it completes less than 95% of what was offered or its p50 exceeds 10 ms.
# The saturated rate is the most a step completed per second.
# bench-durable-load runs $LOAD_THREADS Tokio workers, 8 by default, on the driver's CPUs. Every
# client holds a connection to the leader, so the open-file limit rises to $NOFILE, 65536.
# Pinning and disks are as in run-2648.sh. Each step's report.json stays in <out-dir>, and
# <out-dir>/calibration.tsv lists every step with the CPU cores of bench-durable-load, of the
# driver with it, and of the leader. A finished step is skipped, so the script can be restarted.
set -uo pipefail
out=$(realpath -m "$1")
read -r -a disks <<<"${NODE_DISKS:-/mnt/nvme0 /mnt/nvme1 /mnt/nvme2}"
read -r -a binaries <<<"${BINARIES:-seq=$HOME/bin/seq stream=$HOME/bin/stream}"
read -r -a delays <<<"${DELAYS:-100 500}"
read -r -a waits <<<"${WAITS:-0 default}"
read -r -a client_counts <<<"${CLIENTS:-256 1024}"
read -r -a offers <<<"${OFFERED:-8000 12000 16000 20000 24000 28000 32000 40000 48000 56000 64000 80000 96000 112000 128000}"
threads=${LOAD_THREADS:-8}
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
for pair in "${binaries[@]}"; do
    name=${pair%%=*}
    printf '#!/bin/sh\nexec taskset -c %s %s "$@"\n' "$node_cpus" "${pair#*=}" >"$out/node-$name"
    chmod +x "$out/node-$name"
    echo "$name: ${pair#*=} sha256 $(sha256sum "${pair#*=}" | cut -d' ' -f1)" | tee -a "$out/binaries.txt"
done
echo "nodes: $node_cpus; driver: $driver_cpus; load threads: $threads" | tee "$out/pinning.txt"

tsv=$out/calibration.tsv
[ -f "$tsv" ] || printf 'delay\twait\tclients\ttransport\toffered\tcompleted_per_s\tp50_us\tp99_us\tgenerator_cores\tdriver_cores\tleader_cores\n' >"$tsv"
# One step's row of calibration.tsv, from its report.json; the last field says whether it is ok.
summary() {
    python3 - "$1" <<'EOF'
import json, sys
r = json.load(open(sys.argv[1]))
w = r.get("workload", r.get("partial_workload", {})).get("write", {})
cpu = r.get("workload", {}).get("cpu", {})
load = (r.get("workload", {}).get("load_generator") or {}).get("cpu") or {}
window = cpu.get("window_s") or 8
cores = lambda seconds: "" if seconds is None else round(seconds / window, 2)
lat = w.get("latency", {})
generator = load.get("user_s", 0) + load.get("system_s", 0) if load else None
print(round(w.get("operations_per_second", 0)), (lat.get("p50_ns") or 0) // 1000, (lat.get("p99_ns") or 0) // 1000,
      cores(generator), cores(cpu.get("client", {}).get("total_s")), cores(cpu.get("nodes", {}).get("1", {}).get("total_s")),
      "error" if "error" in r else "ok")
EOF
}

for delay in "${delays[@]}"; do
    ~/netem.sh on "$delay" >/dev/null
    for wait in "${waits[@]}"; do
        for clients in "${client_counts[@]}"; do
            for pair in "${binaries[@]}"; do
                bin=${pair%%=*}
                for offered in "${offers[@]}"; do
                    name=d$delay-w$wait-c$clients-$bin-o$offered
                    if [ ! -f "$out/$name/report.json" ]; then
                        opts=(--load-generator rust --load-threads "$threads" --clients "$clients" --read-clients 0
                            --read-rate 0 --write-rate "$offered" --seconds 8 --warmup 3 --drain 5)
                        [ "$wait" = 0 ] && opts+=(--wal-flush-batch-wait-us 0)
                        for node in 1 2 3; do
                            sudo rm -rf "${disks[$((node - 1))]:?}/cal-n$node"
                            opts+=(--node-data-dir "$node=${disks[$((node - 1))]}/cal-n$node")
                        done
                        rm -rf "${out:?}/$name"
                        taskset -c "$driver_cpus" "$PY" $P/process_profile.py --binary "$out/node-$bin" "${opts[@]}" \
                            --output "$out/$name" >"$out/$name.log" 2>&1
                        rm -f "$out/$name/history.jsonl" "$out/$name/load.json"
                        read -r done_per_s p50 p99 generator driver leader status <<<"$(summary "$out/$name/report.json")"
                        printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$delay" "$wait" "$clients" "$bin" \
                            "$offered" "$done_per_s" "$p50" "$p99" "$generator" "$driver" "$leader" | tee -a "$tsv"
                    else
                        read -r done_per_s p50 p99 generator driver leader status <<<"$(summary "$out/$name/report.json")"
                    fi
                    if [ "$status" != ok ] || [ "${done_per_s:-0}" -lt $((offered * 95 / 100)) ] || [ "${p50:-0}" -gt 10000 ]; then
                        break
                    fi
                done
            done
        done
    done
    ~/netem.sh off >/dev/null
done
for node in 1 2 3; do sudo rm -rf "${disks[$((node - 1))]:?}/cal-n$node"; done
echo "$(date -u +%T) calibration done"
