#!/bin/bash
# Find the saturated write rate of each #2648 row, and write 70% of it into a rates file for
# run-2648.sh.
#
# Usage: calibrate-2648.sh <out-dir> <rates-file>
#
# For each netem delay x flush wait x {16, 256} clients, the driver offers 2,000, 4,000, ... writes/s
# for 8 s each until a row falls short: it completes less than 95% of what was offered or its p50
# exceeds 10 ms. The saturated rate is the most a row completed per second. Pinning and the
# driver's Python are as in run-2648.sh; each step's report.json stays in <out-dir>, and
# <out-dir>/calibration.tsv lists every step with the driver's and the leader's CPU, to tell a
# driver-bound row from a cluster-bound one.
set -uo pipefail
out=$(realpath -m "$1")
rates=$2
read -r -a disks <<<"${NODE_DISKS:-/mnt/nvme0 /mnt/nvme1 /mnt/nvme2}"
cd ~/openraft
P=benchmarks/minimal/scripts
B=$PWD/benchmarks/durable/target/release/bench-durable-node
PY=${PY:-$(~/.local/bin/uv python find 3.14t)}
mkdir -p "$out"

{ read -r node_cpus; read -r driver_cpus; } < <(lscpu -p=CPU,CORE,NODE | grep -v '^#' | awk -F, '$3 == 0 {
    cpus[$2] = cpus[$2] (cpus[$2] == "" ? "" : ",") $1; if (!($2 in seen)) {seen[$2] = 1; order[n++] = $2}}
    END {split_at = int((2 * n + 2) / 3); a = ""; b = "";
        for (i = 0; i < n; i++) {if (i < split_at) a = a (a == "" ? "" : ",") cpus[order[i]];
            else b = b (b == "" ? "" : ",") cpus[order[i]]}
        print a; print b}')
binary=$out/bench-durable-node-pinned
printf '#!/bin/sh\nexec taskset -c %s %s "$@"\n' "$node_cpus" "$B" >"$binary"
chmod +x "$binary"
echo "nodes $node_cpus; driver $driver_cpus"

printf 'delay\twait\tclients\toffered\tcompleted_per_s\tp50_us\tp99_us\tleader_p2a_p50_us\tdriver_cores\tleader_cores\n' \
    >"$out/calibration.tsv"
: >"$rates.new"
for delay in 100 500; do
    ~/netem.sh on "$delay" >/dev/null
    for wait in 0 default; do
        for clients in 16 256; do
            best=0
            for offered in 2000 4000 6000 8000 10000 12000 14000 16000 20000 24000 28000 32000; do
                name=d$delay-w$wait-c$clients-o$offered
                opts=(--clients "$clients" --read-clients 0 --read-rate 0 --write-rate "$offered"
                    --seconds 8 --warmup 3 --drain 5)
                [ "$wait" = 0 ] && opts+=(--wal-flush-batch-wait-us 0)
                for node in 1 2 3; do
                    sudo rm -rf "${disks[$((node - 1))]:?}/cal-n$node"
                    opts+=(--node-data-dir "$node=${disks[$((node - 1))]}/cal-n$node")
                done
                rm -rf "${out:?}/$name"
                taskset -c "$driver_cpus" "$PY" $P/process_profile.py --binary "$binary" "${opts[@]}" \
                    --output "$out/$name" >"$out/$name.log" 2>&1
                line=$(python3 - "$out/$name/report.json" <<'EOF'
import json, sys
r = json.load(open(sys.argv[1]))
w = r.get("workload", r.get("partial_workload", {})).get("write", {})
cpu = r.get("workload", {}).get("cpu", {})
stats = (r.get("runtime_stats") or {}).get("1") or {}
p2a = stats.get("log_stages_us", {}).get("proposed_to_applied", {}).get("p50", "")
window = cpu.get("window_s") or 8
driver = cpu.get("client", {}).get("total_s")
leader = cpu.get("nodes", {}).get("1", {}).get("total_s")
lat = w.get("latency", {})
print(round(w.get("operations_per_second", 0)), (lat.get("p50_ns") or 0) // 1000, (lat.get("p99_ns") or 0) // 1000, p2a,
      "" if driver is None else round(driver / window, 2), "" if leader is None else round(leader / window, 2),
      "error" if "error" in r else "ok")
EOF
                )
                read -r done_per_s p50 p99 p2a driver leader status <<<"$line"
                printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$delay" "$wait" "$clients" "$offered" "$done_per_s" \
                    "$p50" "$p99" "$p2a" "$driver" "$leader" | tee -a "$out/calibration.tsv"
                [ "${done_per_s:-0}" -gt "$best" ] && best=$done_per_s
                if [ "$status" != ok ] || [ "${done_per_s:-0}" -lt $((offered * 95 / 100)) ] || [ "${p50:-0}" -gt 10000 ]; then
                    break
                fi
            done
            echo "$delay $wait $clients $((best * 7 / 10))" | tee -a "$rates.new"
        done
    done
    ~/netem.sh off >/dev/null
done
for node in 1 2 3; do sudo rm -rf "${disks[$((node - 1))]:?}/cal-n$node"; done
mv "$rates.new" "$rates"
echo "rates written to $rates"
