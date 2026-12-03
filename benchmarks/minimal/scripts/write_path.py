#!/usr/bin/env python3
"""Compare revisions, each optionally with Raft config overrides, on write-path rows in paired, rotated rounds.

Each --variant is NAME=REVISION or NAME=REVISION@JSON, where JSON is a Raft config object merged
into every run of that variant. The first variant is the reference of the paired changes.
Variants that name the same revision share one build.

Example:
  write_path.py --variant main=HEAD --variant no-sleep=exp-2602-a --runs 10
"""

import argparse
import json

from benchmark_build import BuildRequest
from benchmark_runner import Plan, Suite
from benchmark_scenarios import Mode, Scenario, add_arguments, selected_features, selected_scenarios, validate

LAN = ("--append-delay-us", "20", "--flush-delay-us", "200", "--network-delay-us", "100")
FAST = ("--flush-delay-us", "50", "--network-delay-us", "25")
SATURATED = ("--append-delay-us", "250", "--flush-delay-us", "250", "--network-delay-us", "500")

# (label, write clients, writes, extra bench arguments)
ROWS = [
    ("1-client/no-delay", 1, 5000, ()),
    ("1-client/fast", 1, 5000, FAST),
    ("1-client/lan", 1, 5000, LAN),
    ("16-client/lan", 16, 32000, LAN),
    ("256-client/no-delay", 256, 102400, ()),
    ("256-client/lan", 256, 102400, LAN),
    ("1024-client/saturated", 1024, 262144, SATURATED),
]


def parse_variant(text):
    name, separator, rest = text.partition("=")
    if not separator or not name or not rest:
        raise argparse.ArgumentTypeError("a variant is NAME=REVISION or NAME=REVISION@JSON")
    revision, _, config = rest.partition("@")
    config = json.loads(config) if config else {}
    if not isinstance(config, dict):
        raise argparse.ArgumentTypeError("a variant's config must be a JSON object")
    return name, revision, config


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    add_arguments(parser)
    parser.add_argument("--variant", type=parse_variant, action="append", required=True)
    args = parser.parse_args()
    validate(args, parser)
    names = [name for name, _, _ in args.variant]
    if len(set(names)) != len(names) or len(names) < 2:
        parser.error("give at least two variants with distinct names")
    rows = selected_scenarios(args, [Scenario(label, clients, writes, extra=extra) for label, clients, writes, extra in ROWS])
    builds, modes = {}, []
    for name, revision, config in args.variant:
        build = f"rev-{revision}"
        builds.setdefault(build, BuildRequest(build, revision=revision, features=selected_features(args),
                                              lockfile=args.lockfile, toolchain=args.toolchain))
        modes.append(Mode(name, config=config, build=build))
    Suite(args, Plan(rows, modes, builds)).run()


if __name__ == "__main__":
    main()
