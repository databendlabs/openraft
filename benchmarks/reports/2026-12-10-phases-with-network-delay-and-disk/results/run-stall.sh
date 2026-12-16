#!/bin/bash
# Rerun #2708's streamed 256-client row, 100 us of netem and no flush wait, untraced, and watch
# its chunk closes (#2732).
#
# Usage: [BIN=node] [EVICT=n] run-stall.sh <out-dir> <name> [chunk_max_records]
#
# BIN is the node binary, ~/bin/inst by default, the node that instrument_stall.py builds; its
# nodes write each step of a chunk close and every slow flush batch, append or eviction to their
# process.log as `ORB ` lines, which go to orb-n<node>.txt in the run's directory. EVICT and
# chunk_max_records reach such a node as ORB_EVICT_PER_INSERT and ORB_CHUNK_MAX_RECORDS. From 20 s
# to 40 s after the start, sample_stall.py samples every node's threads, with a blocked thread's
# kernel stack, and the nodes' disks every 10 ms, on the CPUs of NUMA node 1, into
# <name>-samples.jsonl.zst. <name>-clock.txt holds the wall and monotonic clocks read together,
# <name>-pids.txt each node's PID, and files-n<node>.txt each node's files, as in run-cap.sh.
# Pinning and disks are as in run-2648.sh. A finished run is skipped.
set -uo pipefail
out=$(realpath -m "$1") name=$2 records=${3:-}
read -r -a disks <<<"${NODE_DISKS:-/mnt/nvme0 /mnt/nvme1 /mnt/nvme2}"
rate=21728 warmup=5 seconds=30 drain=5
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
side=$(lscpu -p=CPU,NODE | grep -v '^#' | awk -F, '$2 == 1 {printf "%s%s", (n++ ? "," : ""), $1}')
bin=${BIN:-$HOME/bin/inst}
printf '#!/bin/sh\nexec taskset -c %s %s "$@"\n' "$node_cpus" "$bin" >"$out/node-inst"
chmod +x "$out/node-inst"
[ -f "$out/$name/report.json" ] && { echo "skip $name"; exit 0; }
rm -rf "${out:?}/$name"
devs=()
for d in "${disks[@]}"; do devs+=("$(basename "$(findmnt -n -o SOURCE "$d")")"); done
writes=$((rate * (warmup + seconds + drain) * 12 / 10 + 1000))
opts=(--load-generator rust --clients 256 --read-clients 0 --read-rate 0 --write-rate $rate --warmup $warmup
    --seconds $seconds --drain $drain --wal-flush-batch-wait-us 0 --history-every 1 --history-capacity $writes)
for node in 1 2 3; do
    sudo rm -rf "${disks[$((node - 1))]:?}/$name-n$node"
    opts+=(--node-data-dir "$node=${disks[$((node - 1))]}/$name-n$node")
done
~/netem.sh on 100 >/dev/null
echo "$(date -u +%T) $name rate $rate records ${records:-default}"
ORB_EVICT_PER_INSERT=${EVICT:-} ORB_CHUNK_MAX_RECORDS=$records taskset -c "$driver_cpus" "$PY" $P/process_profile.py --binary "$out/node-inst" \
    "${opts[@]}" --output "$out/$name" >"$out/$name.log" 2>&1 &
driver=$!
start=$(date +%s.%N)
pids=()
for _ in $(seq 1 600); do
    mapfile -t pids < <(pgrep -f -- "$bin --backend")
    [ "${#pids[@]}" -ge 3 ] && pgrep -f "bench-durable-load .*--run-id" >/dev/null && break
    sleep 0.1
done
python3 -c 'import time; print(time.time_ns(), time.monotonic_ns())' >"$out/$name-clock.txt"
for p in "${pids[@]}"; do echo "$p $(tr '\0' ' ' </proc/$p/cmdline | grep -o -- '--id [0-9]*')"; done >"$out/$name-pids.txt"
cat "$out/$name-pids.txt"
sleep "$(python3 -c "print(max(0, 20 - ($(date +%s.%N) - $start)))")"
sudo taskset -c "$side" python3 ~/sample_stall.py "$out/$name-samples.jsonl" 20 0.01 "${devs[@]}" -- "${pids[@]}" &
sampler=$!
wait "$driver" || echo "FAILED $name: $(tail -1 "$out/$name.log")"
wait "$sampler"
~/netem.sh off >/dev/null
for node in 1 2 3; do
    grep -h '^ORB ' "$out/$name/node-$node/process.log" >"$out/$name/orb-n$node.txt" 2>/dev/null
    find "${disks[$((node - 1))]}/$name-n$node" -type f -exec stat -c '%.9W %.9Y %s %n' {} + 2>/dev/null |
        sort -n >"$out/$name/files-n$node.txt"
    sudo rm -rf "${disks[$((node - 1))]:?}/$name-n$node"
done
sudo chown ubuntu: "$out/$name-samples.jsonl"
zstd -q --rm -T0 "$out/$name-samples.jsonl"
python3 - "$out/$name/report.json" <<'EOF'
import json, sys
w = json.load(open(sys.argv[1]))["workload"]["write"]
print(f'  {w["operations_per_second"]:.0f} w/s  p50 {w["latency"]["p50_ns"] / 1000:.0f} us  p99 {w["latency"]["p99_ns"] / 1000:.0f} us  {w["outcomes"]}')
EOF
wc -l "$out/$name"/orb-n*.txt
