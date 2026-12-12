#!/usr/bin/env python3
"""Run one write workload against three-node clusters of each build's `raft-kv-log-wal-sm-mem`.

    run-releases.py --out DIR --load BENCH_DURABLE_LOAD --build NAME=BINARY... --row SPEC...
                    [--rounds N] [--ram DIR] [--ssd DIR]

A row SPEC is `NAME:CLIENTS:RATE:DISK`, DISK `ram` or `ssd`: CLIENTS writers offer RATE writes/s
for the measured window. Each round runs every row once per build, the builds in an order that
rotates each round, so that a drift of the machine's load touches every build alike.

Each run starts three example nodes, unmodified, with their data under the row's disk, joins
them into one cluster through the example's HTTP API, and runs `bench-durable-load`: the same
load generator, arrivals and keys for every build. It samples the nodes' CPU time at the edges
of the measured window, then stops the nodes and removes their data. One JSON per run goes to
DIR/runs/.
"""
import argparse
import http.client
import json
import os
import shutil
import subprocess
import threading
import time
from pathlib import Path

NODES = (1, 2, 3)
WARMUP, SECONDS, DRAIN = 3, 10, 3


def request(address, method, path, body=None, timeout=5):
    host, port = address.split(":")
    connection = http.client.HTTPConnection(host, int(port), timeout=timeout)
    try:
        payload = None if body is None else json.dumps(body)
        headers = {} if body is None else {"Content-Type": "application/json"}
        connection.request(method, path, payload, headers)
        response = connection.getresponse()
        data = response.read()
        if response.status != 200:
            raise RuntimeError(f"{method} {path} on {address}: HTTP {response.status} {data[:200]!r}")
        return json.loads(data)
    finally:
        connection.close()


def wait(check, label, seconds=30):
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except (OSError, RuntimeError, http.client.HTTPException, ValueError) as error:
            last = error
        time.sleep(0.05)
    raise TimeoutError(f"{label}: {last}")


def api(node):
    return f"127.0.0.1:{41000 + node}"


def raft(node):
    return f"127.0.0.1:{42000 + node}"


def metrics(node):
    return request(api(node), "GET", "/metrics")["Ok"]


def start_cluster(binary, root, log):
    processes = {}
    env = dict(os.environ, RUST_LOG="error")
    for node in NODES:
        data = root / f"node-{node}"
        command = [binary, "--id", str(node), "--api-addr", api(node), "--raft-addr", raft(node),
                   "--data-dir", str(data)]
        processes[node] = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT, env=env)
    for node in NODES:
        wait(lambda: metrics(node) is not None, f"node {node} serves /metrics")
    request(api(1), "POST", "/init", [])
    wait(lambda: metrics(1)["state"] == "Leader" and (metrics(1)["last_applied"] or {}).get("index", 0) >= 1,
         "node 1 leads and applied its first entry")
    for node in (2, 3):
        request(api(1), "POST", "/add-learner", {"node_id": node, "api_addr": api(node), "raft_addr": raft(node)})
    request(api(1), "POST", "/change-membership", [1, 2, 3], timeout=30)
    wait(lambda: all(metrics(node)["current_leader"] == 1 for node in NODES), "every node follows node 1")
    return processes


def stop_cluster(processes):
    for process in processes.values():
        process.terminate()
    for process in processes.values():
        try:
            process.wait(10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def cpu_seconds(pid):
    """User plus system CPU seconds of `pid`, from `ps`, at a resolution of 10 ms on macOS."""
    found = subprocess.run(["ps", "-o", "time=", "-p", str(pid)], capture_output=True, text=True, timeout=10)
    minutes, seconds = found.stdout.strip().split(":")
    return int(minutes) * 60 + float(seconds)


def sample_cpu(processes, origin_ns, samples):
    for edge, at in (("start", WARMUP), ("end", WARMUP + SECONDS)):
        time.sleep(max(0, origin_ns / 1e9 + at - time.monotonic()))
        samples[edge] = {node: cpu_seconds(process.pid) for node, process in processes.items()}


def run(args, build, binary, row, round_number):
    name, clients, rate, disk = row
    out = args.out / "runs" / f"{name}-r{round_number}-{build}.json"
    if out.exists():
        print(f"skip {out.name}", flush=True)
        return
    root = (args.ram if disk == "ram" else args.ssd) / f"{name}-r{round_number}-{build}"
    shutil.rmtree(root, ignore_errors=True)
    root.mkdir(parents=True)
    logs = args.out / "logs"
    logs.mkdir(parents=True, exist_ok=True)
    with (logs / f"{out.stem}.log").open("w") as log:
        processes = start_cluster(binary, root, log)
        try:
            origin_ns = time.monotonic_ns()
            samples = {}
            sampler = threading.Thread(target=sample_cpu, args=(processes, origin_ns, samples))
            sampler.start()
            load_out = root / "load.json"
            nodes = [option for node in NODES for option in ("--node", f"{node}={api(node)}")]
            command = [str(args.load), *nodes, "--leader-id", "1", "--origin-ns", str(origin_ns),
                       "--write-rate", str(rate), "--clients", str(clients), "--warmup", str(WARMUP),
                       "--seconds", str(SECONDS), "--drain", str(DRAIN), "--request-timeout", "5",
                       "--queue-capacity", "8192", "--keys", "1024", "--payload-bytes", "256",
                       "--hot-key-percent", "0", "--seed", str(round_number), "--run-id", out.stem,
                       "--history-every", "0", "--history-capacity", "1", "--threads", "4",
                       "--output", str(load_out)]
            subprocess.run(command, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=WARMUP + SECONDS + DRAIN + 60)
            sampler.join()
            load = json.loads(load_out.read_text())
            alive = all(process.poll() is None for process in processes.values())
        finally:
            stop_cluster(processes)
    shutil.rmtree(root, ignore_errors=True)
    result = {"build": build, "row": name, "round": round_number, "clients": clients, "rate": rate, "disk": disk,
              "window_s": SECONDS, "nodes_alive": alive, "stats": load["stats"], "leader": load["leader"],
              "started_ns": load["started_ns"], "generator_late": load["generator_late"],
              "cpu": {edge: {str(node): value for node, value in sample.items()} for edge, sample in samples.items()}}
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result))
    completed = load["stats"]["outcomes"].get("completed_in_window", 0)
    print(f"{time.strftime('%H:%M:%S')} {out.stem}: {completed / SECONDS:,.0f} writes/s", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--load", type=Path, required=True)
    parser.add_argument("--build", action="append", required=True, help="NAME=BINARY")
    parser.add_argument("--row", action="append", required=True, help="NAME:CLIENTS:RATE:DISK")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--first-round", type=int, default=1)
    parser.add_argument("--ram", type=Path, default=Path("/Volumes/orb-ram"))
    parser.add_argument("--ssd", type=Path, default=Path("/tmp/openraft-releases-ssd"))
    args = parser.parse_args()
    builds = [tuple(item.split("=", 1)) for item in args.build]
    rows = []
    for item in args.row:
        name, clients, rate, disk = item.split(":")
        assert disk in ("ram", "ssd"), item
        rows.append((name, int(clients), int(rate), disk))
    for round_number in range(args.first_round, args.rounds + 1):
        shift = (round_number - 1) % len(builds)
        order = builds[shift:] + builds[:shift]
        for row in rows:
            for build, binary in order:
                run(args, build, binary, row, round_number)


main()
