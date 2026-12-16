#!/bin/bash
# One step of `git bisect run` for #2733, run in the bisect worktree: build HEAD's
# raft-kv-log-wal-sm-mem, run it, the good build and v0.10.2 on the RAM-disk row with 16 clients
# at 4,200 writes/s, ROUNDS rounds interleaved, 4 by default, and mark HEAD good or bad by which
# side of the two builds' medians of CPU per write its median lies. A median within a quarter of
# the gap from the middle runs ROUNDS more rounds first. A failed build is skipped (125).
#
# It takes run-releases.py from $R, bench-durable-load from $R/bin/load, and each build from
# $R/bin/<9-hex commit>: v0.10.0 6a6c8e71e, v0.10.2 949610b8a, and the good end GOOD_BIN, v0.10.0 by
# default. Each step's runs go to $R/$STEPS/<commit>, STEPS steps by default, and its verdict to
# $R/bisect-steps.log.
set -uo pipefail
R=${R:-/tmp/openraft-releases}
B=$R/bin
rounds=${ROUNDS:-4}
E=examples/raft-kv-log-wal-sm-mem
sha=$(git rev-parse --short=9 HEAD)
if [ ! -x "$B/$sha" ]; then
    cargo +nightly-2026-11-20 build -q --release --manifest-path $E/Cargo.toml >"$R/build-$sha.log" 2>&1 || exit 125
    cp $E/target/release/raft-kv-log-wal-sm-mem "$B/$sha"
fi
out=$R/${STEPS:-steps}/$sha
run() {
    python3 $R/run-releases.py --out "$out" --load $B/load --build "v0.10.0=$B/${GOOD_BIN:-6a6c8e71e}" \
        --build "cand=$B/$sha" --build "v0.10.2=$B/949610b8a" --row ram-c16:16:4200:ram \
        --rounds "$1" --first-round "$2" >>"$out.log" 2>&1
}
verdict() {
    python3 - "$out" <<'EOF'
import glob, json, statistics, sys
cpu = {}
for f in glob.glob(sys.argv[1] + "/runs/*.json"):
    r = json.load(open(f))
    done = r["stats"]["outcomes"].get("completed_in_window", 0)
    used = sum(r["cpu"]["end"][n] - r["cpu"]["start"][n] for n in r["cpu"]["start"])
    cpu.setdefault(f.rsplit("-", 1)[1][:-5], []).append(used / done * 1e6)
if not cpu.get("cand"):
    print("skip: no run of the candidate completed")
    sys.exit()
old, new, cand = (statistics.median(cpu[b]) for b in ("v0.10.0", "v0.10.2", "cand"))
middle, gap = (old + new) / 2, new - old
kind = "unsure" if gap <= 0 or abs(cand - middle) < gap / 4 else ("good" if cand < middle else "bad")
print(f"{kind} cand {cand:.1f} v0.10.0 {old:.1f} v0.10.2 {new:.1f} rounds {len(cpu['cand'])}")
EOF
}
mkdir -p "$out"
run "$rounds" 1
v=$(verdict)
case $v in
    unsure*) run $((2 * rounds)) $((rounds + 1)); v=$(verdict) ;;
    skip*) ;;
esac
echo "$(date +%T) $sha $(git log -1 --format=%s | cut -c1-70): $v" | tee -a $R/bisect-steps.log
case $v in
    skip*) exit 125 ;;
    good*) exit 0 ;;
    bad*) exit 1 ;;
    *) case $(echo "$v" | awk '{print ($3 < ($5 + $7) / 2) ? "good" : "bad"}') in good) exit 0 ;; *) exit 1 ;; esac ;;
esac
