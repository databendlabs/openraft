"""Medians over the rounds of each row of a run directory: stage p50s from the bench's runtime stats,
the recorded delays, and each stage's remainder over the delays on its path.

Usage: analyze.py RUN_DIR, which holds ROW-rN.json, ROW-rN.err and ROW-rN.load for each row and round."""
import json, re, statistics, sys
from pathlib import Path

D = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(".")
ROWS = ["none", "append", "flush", "network", "apply-read", "apply-io", "lan"]
STAGES = {"1": "proposed→received", "2": "received→submitted", "3": "submitted→persisted",
          "4": "persisted→committed", "5": "committed→applied", "1~5": "proposed→applied"}

def run(path):
    err = path.with_suffix(".err").read_text()
    # The runtime stats table: samples, then p0.1, p1, p5, p10, p50, p90, p99 and p99.9.
    stages = {}
    for k, name in STAGES.items():
        line = next(l for l in err.splitlines() if f"│ {k}:{name}" in l)
        cells = [c.strip().replace(",", "") for c in line.split("│")[2:-1]]
        stages[k] = float(cells[5])
    report = json.loads(path.read_text().splitlines()[-1])
    delays = report["delays"]
    load = path.with_suffix(".load").read_text().replace("load averages:", "load average:").split("load average: ")[1].replace(",", " ").split()[0]
    return {"stages": stages, "waits": delays["waits"], "links": delays["links"],
            "p50": report["request_p50_ns"] / 1000, "load": float(load)}

med = statistics.median
out = {}
for row in ROWS:
    runs = [run(p) for p in sorted(D.glob(f"{row}-r*.json"))]
    out[row] = runs
    stage = {k: med(r["stages"][k] for r in runs) for k in STAGES}
    print(f"\n## {row}: {len(runs)} rounds, load {min(r['load'] for r in runs):.1f}–{max(r['load'] for r in runs):.1f}, "
          f"client p50 {med(r['p50'] for r in runs):.0f} µs")
    print("stage p50: " + ", ".join(f"{k} {v:.0f}" for k, v in stage.items()))
    kinds = sorted(set(k for r in runs for k in r["waits"]))
    for kind in kinds:
        g = lambda part, stat: med(r["waits"][kind][part][stat] for r in runs)
        print(f"  {kind:16} requested {g('requested','mean'):6.1f}  actual mean {g('actual','mean'):6.1f} p50 {g('actual','p50'):6.1f}"
              f"  over {med(r['waits'][kind]['over_requested_mean_us'] for r in runs):5.1f} = dispatch {g('dispatch','mean'):4.1f}"
              f" + sleep over {g('sleep','mean') - g('requested','mean'):5.1f} + resume {g('resume','mean'):4.1f}")
    for link in sorted(set(k for r in runs for k in r["links"])):
        held = lambda stat: med(r["links"][link]["taken_to_yielded"][stat] for r in runs)
        late = med(r["links"][link]["late"] / r["links"][link]["count"] for r in runs)
        print(f"  link {link:11} taken→yielded mean {held('mean'):6.1f} p50 {held('p50'):6.1f}  late {late:.0%}")
