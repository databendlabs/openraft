#!/usr/bin/env bash
# Writes a Markdown report of a cargo-mutants output directory: the count of each outcome, then
# every mutant that survived or timed out.
#
# Usage: mutants-report.sh <mutants.out directory>
set -euo pipefail

dir=$1

# The number of mutants in the outcome file `$1.txt`, or 0 without the file.
count() {
    if [ -f "$dir/$1.txt" ]; then
        grep -c . "$dir/$1.txt" || true
    else
        echo 0
    fi
}

echo "### Mutants"
echo
echo "| Caught | Survived | Timed out | Unviable |"
echo "|-------:|---------:|----------:|---------:|"
echo "| $(count caught) | $(count missed) | $(count timeout) | $(count unviable) |"

for outcome in missed timeout; do
    if [ -s "$dir/$outcome.txt" ]; then
        echo
        case $outcome in
            missed) echo "No test kills these mutants:" ;;
            timeout) echo "These mutants made the tests time out:" ;;
        esac
        echo
        sed -e 's/^/- `/' -e 's/$/`/' "$dir/$outcome.txt"
    fi
done
