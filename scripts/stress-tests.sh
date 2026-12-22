#!/usr/bin/env bash
# Runs the test binaries of the `tests` crate again and again, to reproduce failures that only show
# on a loaded machine, and counts the failed cases.
#
# Usage: stress-tests.sh [--rounds N] [--copies N] [--filter PATTERN] [TEST]...
#
# - TEST: a test target of `tests/`, such as `client_api` [default: every target].
# - --rounds: how many times to run each binary [default: 10].
# - --copies: copies of a binary that run at once [default: 1]. One copy loads the machine as
#   `cargo test` does, and each further copy adds that load again.
# - --filter: run only the cases whose names contain PATTERN.
#
# Each round runs the binaries one after another, as `cargo test` does. RUST_TEST_THREADS sets the
# threads of each binary. The output of every run is kept under target/stress-tests/, with the
# tracing logs of the first 5 failed runs, and the exit status is 1 if a run failed.
set -euo pipefail

usage() {
    echo "usage: $0 [--rounds N] [--copies N] [--filter PATTERN] [TEST]..." >&2
    exit 2
}

rounds=10
copies=1
filter=
while [ $# -gt 0 ]; do
    case $1 in
        --rounds) [ $# -ge 2 ] || usage; rounds=$2; shift 2 ;;
        --copies) [ $# -ge 2 ] || usage; copies=$2; shift 2 ;;
        --filter) [ $# -ge 2 ] || usage; filter=$2; shift 2 ;;
        -*) usage ;;
        *) break ;;
    esac
done
for n in "$rounds" "$copies"; do
    case $n in
        '' | *[!0-9]* | 0) usage ;;
    esac
done

cd "$(dirname "$0")/.."
out=$PWD/target/stress-tests/$(date +%Y%m%d-%H%M%S)
mkdir -p "$out"

targets=(--tests)
if [ $# -gt 0 ]; then
    targets=()
    for test in "$@"; do
        targets+=(--test "$test")
    done
fi
cargo test --manifest-path tests/Cargo.toml "${targets[@]}" --no-run \
    --message-format=json-render-diagnostics > "$out/build.json"

# The integration test binaries; `--tests` also builds the unit tests of the crate's lib and bin.
binaries=$(grep '"kind":\["test"\]' "$out/build.json" | grep -o '"executable":"[^"]*"' | cut -d'"' -f4 || true)
if [ -z "$binaries" ]; then
    echo "no test binary was built" >&2
    exit 1
fi

# Each run gets its own directory, where `ut_harness` writes its tracing logs to `_log/`. They can
# take 150 MB a run, so only those of the first 5 failed runs are kept.
kept=0
for round in $(seq "$rounds"); do
    for binary in $binaries; do
        name=$(basename "$binary" | sed 's/-[0-9a-f]*$//')
        for copy in $(seq "$copies"); do
            run=$out/$name.$round.$copy
            mkdir -p "$run"
            (
                cd "$run"
                status=0
                "$binary" ${filter:+"$filter"} > "$run.log" 2>&1 || status=$?
                echo "$status" > "$run.log.status"
                [ "$status" -ne 0 ] || rm -rf "$run"
            ) &
        done
        wait
        for copy in $(seq "$copies"); do
            run=$out/$name.$round.$copy
            [ -d "$run" ] || continue
            if [ "$kept" -lt 5 ]; then
                kept=$((kept + 1))
            else
                rm -rf "$run"
            fi
        done
    done
    failed=$(awk '$1 != 0 { n++ } END { print n + 0 }' "$out"/*.status)
    echo "round $round of $rounds done, $failed failed runs so far"
done

runs=$(cat "$out"/*.status | wc -l | tr -d ' ')
failed=$(awk '$1 != 0 { n++ } END { print n + 0 }' "$out"/*.status)
echo
echo "$failed of $runs runs failed. Output: $out"
[ "$failed" -eq 0 ] && exit 0

# One line for each failed case: its binary, its name, and the first line of its error.
awk '
    function flush() {
        if (name != "") print bin "::" name "\t(no error line)"
        name = ""
    }
    FNR == 1 { flush(); bin = FILENAME; sub(/.*\//, "", bin); sub(/\..*/, "", bin) }
    /^---- .* stdout ----$/ { flush(); name = $2; next }
    name != "" && /^Error: / { print bin "::" name "\t" substr($0, 1, 100); name = ""; next }
    name != "" && / panicked at / { getline msg; print bin "::" name "\tpanic: " substr(msg, 1, 93); name = ""; next }
    /^failures:$/ { flush() }
    END { flush() }
' "$out"/*.log > "$out/failures.tsv"

if [ -s "$out/failures.tsv" ]; then
    echo
    echo "Failed cases, with the first line of each error:"
    sort "$out/failures.tsv" | uniq -c | sort -rn | head -n 40
fi

crashed=$(for status in "$out"/*.status; do
    log=${status%.status}
    if [ "$(cat "$status")" != 0 ] && ! grep -q '^test result: FAILED' "$log"; then
        echo "  $log"
    fi
done)
if [ -n "$crashed" ]; then
    echo
    echo "Runs that exited without a test result:"
    echo "$crashed"
fi
exit 1
