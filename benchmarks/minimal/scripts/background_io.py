#!/usr/bin/env python3
"""Compare waiting for apply() I/O with background I/O limits of 1, 2 and 4, in paired, rotated rounds.

Every mode runs the same build. "wait" pays the I/O delay inside apply(); "bg-N" passes
--apply-background-io N, so apply() publishes its entries and returns while at most N
background tasks pay the delay and send the responses. Paired changes are against "wait".
"""

import argparse

from benchmark_build import BuildRequest
from benchmark_runner import Plan, Suite
from benchmark_scenarios import Mode, Scenario, add_arguments, selected_features, selected_scenarios, validate

LIMITS = [1, 2, 4]

MODES = [Mode("wait", extra=("--measure-apply",))] + [
    Mode(f"bg-{limit}", extra=("--measure-apply", "--apply-background-io", str(limit))) for limit in LIMITS
]

# (label, write clients, writes, I/O delay µs per apply() call, delay µs per entry, write rate or None)
ROWS = [
    ("1-client/io=500", 1, 2000, 500, 0, None),
    ("1-client/io=500/entry=10", 1, 2000, 500, 10, None),
    ("paced-50k/io=500", 256, 102400, 500, 0, 50000),
    ("paced-50k/io=500/entry=10", 256, 102400, 500, 10, 50000),
    ("saturated/io=500", 256, 102400, 500, 0, None),
    ("saturated/io=1000", 256, 102400, 1000, 0, None),
    ("saturated/io=2000", 256, 102400, 2000, 0, None),
    ("saturated/io=500/entry=10", 256, 102400, 500, 10, None),
    ("saturated/entry=10", 256, 102400, 0, 10, None),
]


def scenarios():
    result = []
    for label, clients, writes, io_us, entry_us, rate in ROWS:
        extra = ("--write-rate", str(rate)) if rate else ()
        result.append(Scenario(label, clients, writes, io_us=io_us, entry_us=entry_us, extra=extra))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    add_arguments(parser)
    args = parser.parse_args()
    validate(args, parser)
    rows = selected_scenarios(args, scenarios())
    request = BuildRequest("target", features=selected_features(args), lockfile=args.lockfile, toolchain=args.toolchain)
    prebuilt = {"target": args.binary_manifest} if args.binary_manifest else {}
    plan = Plan(rows, MODES, {"target": request}, prebuilt=prebuilt)
    Suite(args, plan).run()


if __name__ == "__main__":
    main()
