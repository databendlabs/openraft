#!/usr/bin/env python3
"""Compare log reads without and with a hot-tail cache, in paired, rotated rounds.

Every run uses the realistic profile (--profile), where a log read pays --cache-miss-us once if
any entry it returns is older than the newest --cache-entries entries, plus its bytes at
--log-read-bytes-per-second. Replication and the state-machine worker both read through it.
"no-cache" sets --cache-entries 0, so every read misses, like a store that reads every range
from disk; "cache-N" models a hot-tail cache of the newest N entries. Paired changes are against
"no-cache".
"""

import argparse

from benchmark_build import BuildRequest
from benchmark_runner import Plan, Suite
from benchmark_scenarios import Mode, Scenario, add_arguments, selected_features, selected_scenarios, validate

CACHES = [256, 4096]
MODES = [Mode("no-cache", extra=("--cache-entries", "0"))] + [
    Mode(f"cache-{entries}", extra=("--cache-entries", str(entries))) for entries in CACHES
]

LAN = ("--append-delay-us", "20", "--flush-delay-us", "200", "--network-delay-us", "100")

# (label, write clients, writes, miss µs, miss bandwidth bytes/s or 0, extra bench arguments)
ROWS = [
    ("1-client/miss=100", 1, 2000, 100, 0, ()),
    ("16-client/miss=100", 16, 16000, 100, 0, ()),
    ("256-client/miss=100", 256, 51200, 100, 0, ()),
    ("256-client/miss=500", 256, 51200, 500, 0, ()),
    ("256-client/miss=100/100MB/s", 256, 51200, 100, 100_000_000, ()),
    ("256-client/lan/miss=100", 256, 51200, 100, 0, LAN),
]


def scenarios():
    result = []
    for label, clients, writes, miss_us, bandwidth, extra in ROWS:
        flags = ("--cache-miss-us", str(miss_us)) + extra
        if bandwidth:
            flags += ("--log-read-bytes-per-second", str(bandwidth))
        result.append(Scenario(label, clients, writes, extra=flags))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    add_arguments(parser)
    args = parser.parse_args()
    if not args.profile:
        parser.error("hot_tail.py models reads with the realistic profile: pass --profile")
    if args.cache_entries is not None or args.cache_miss_us is not None:
        parser.error("the modes set --cache-entries and the rows set --cache-miss-us")
    validate(args, parser)
    rows = selected_scenarios(args, scenarios())
    request = BuildRequest("target", features=selected_features(args), lockfile=args.lockfile, toolchain=args.toolchain)
    prebuilt = {"target": args.binary_manifest} if args.binary_manifest else {}
    Suite(args, Plan(rows, MODES, {"target": request}, prebuilt=prebuilt)).run()


if __name__ == "__main__":
    main()
