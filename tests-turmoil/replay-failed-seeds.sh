#!/usr/bin/env bash
# Replays the seeds of failed-seeds.txt that use one membership type, as PR CI does.
#
# Usage: replay-failed-seeds.sh <default|threshold> [<evidence prefix>]
#
# The replay of seed S writes its log to <prefix>-S.log and its crash file to <prefix>-S.json; the
# prefix defaults to target/replay. Every listed seed runs, and the script fails if any of them
# failed.
set -euo pipefail

membership=$1
prefix=${2:-target/replay}
case $membership in
    default) features=() ;;
    threshold) features=(--features threshold-membership) ;;
    *)
        echo "unknown membership type: $membership; expected default or threshold" >&2
        exit 2
        ;;
esac

cd "$(dirname "$0")"
mkdir -p "$(dirname "$prefix")"

status=0
count=0
while read -r type args; do
    if [ "$type" != "$membership" ]; then
        continue
    fi
    seed=$(sed -E 's/.*--reproduce ([0-9]+).*/\1/' <<<"$args")
    echo "=== replay of seed $seed: $args"
    # `args` holds the fuzzer's arguments, so it is split into words on purpose.
    # shellcheck disable=SC2086
    if ! cargo run --release --bin fuzz ${features[@]+"${features[@]}"} -- $args \
        --crash-file "$prefix-$seed.json" 2>&1 | tee "$prefix-$seed.log"; then
        echo "=== seed $seed FAILED"
        status=1
    fi
    count=$((count + 1))
done < <(sed -e 's/#.*//' failed-seeds.txt | grep -vE '^[[:space:]]*$' || true)

echo "=== replayed $count seeds of membership type $membership"
exit $status
