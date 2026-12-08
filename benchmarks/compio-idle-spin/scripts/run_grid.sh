#!/bin/bash
# Run the grid of benchmarks/compio-idle-spin on a Linux machine. Each run appends one JSON line.
# PARTS (default `base`) names the parts to run:
#
# - `base`: the grid to <out-dir>/results.jsonl, an idle cluster to idle.jsonl, and hand-offs after
#   0.5 to 2 ms of idle to long_gaps.jsonl. The last part of every repetition runs with no spin
#   window while one `nice -n 19` busy loop per vCPU keeps every vCPU awake, labelled `busy`.
# - `net-delay`: the cluster with one-way network delays of 0, 20, 100 and 500 µs, to
#   net_delay.jsonl.
# - `sqpoll`: the hand-off and the cluster with and without io_uring's SQPOLL thread, each with
#   no spin window and with 50 µs, to sqpoll.jsonl.
#
#   benchmarks/compio-idle-spin/scripts/run_grid.sh <out-dir>
#   PARTS=net-delay benchmarks/compio-idle-spin/scripts/run_grid.sh <out-dir>
#   PARTS="base net-delay sqpoll" benchmarks/compio-idle-spin/scripts/run_grid.sh <out-dir>
#
# REPS (default 3) sets how many times each part runs; the repetitions are interleaved. Each row
# is a fresh process. `summarize.py <out-dir>` turns the output into tables.
set -euo pipefail

out=${1:?usage: run_grid.sh <out-dir>}
crate=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$out"

PARTS=${PARTS:-base}
REPS=${REPS:-3}
WINDOWS="0 10 50 100"
GAPS="0 5 20 50 80 200 1000 5000"
NET_DELAYS="0 20 100 500"
NET_WINDOWS="0 50 100"
SQPOLL_IDLE_MS=10

has_part() {
  case " $PARTS " in *" $1 "*) return 0 ;; *) return 1 ;; esac
}

for file in $(has_part base && echo results.jsonl idle.jsonl long_gaps.jsonl) \
            $(has_part net-delay && echo net_delay.jsonl) \
            $(has_part sqpoll && echo sqpoll.jsonl); do
  test -e "$out/$file" && { echo "$out/$file exists; refusing to overwrite it" >&2; exit 1; }
done

{
  echo "date: $(date -u +%FT%TZ)"
  echo "kernel: $(uname -r)"
  echo "vcpus: $(nproc)"
  lscpu | grep -E 'Model name|Hypervisor|Thread|Core|Socket' || true
  echo "cpuidle driver: $(cat /sys/devices/system/cpu/cpuidle/current_driver 2>/dev/null || echo none)"
  echo "rustc: $(rustc --version)"
  echo "commit: $(git -C "$crate" log --oneline -1)"
} > "$out/env.txt"

cargo build --release --manifest-path "$crate/Cargo.toml"
bin=$crate/target/release/compio-idle-spin

busy_pids=()
busy_on() {
  for _ in $(seq "$(nproc)"); do
    nice -n 19 sh -c 'while :; do :; done' &
    busy_pids+=($!)
  done
  sleep 1
}
busy_off() {
  if [ ${#busy_pids[@]} -gt 0 ]; then
    kill "${busy_pids[@]}" 2>/dev/null || true
    wait "${busy_pids[@]}" 2>/dev/null || true
  fi
  busy_pids=()
  sleep 1
}
trap busy_off EXIT

row() { # file control args...
  local file=$1 control=$2
  shift 2
  echo "+ $control $*" >&2
  timeout 120 "$bin" "$@" --control "$control" >> "$out/$file" || echo "FAILED: $control $*" >&2
}

handoff_grid() { # control windows
  local control=$1 windows=$2
  for w in $windows; do
    for g in $GAPS; do
      local n=2000
      [ "$g" -ge 5000 ] && n=1000
      row results.jsonl "$control" handoff --window-us "$w" --gap-us "$g" --samples "$n"
    done
  done
}

cluster_grid() { # control windows
  local control=$1 windows=$2
  for c in 1 16; do
    for w in $windows; do
      row results.jsonl "$control" cluster --window-us "$w" --clients "$c" --warmup-s 2 --secs 10
    done
  done
}

if has_part base; then
  for rep in $(seq "$REPS"); do
    echo "== base rep $rep $(date -u +%T)" >&2
    handoff_grid none "$WINDOWS"
    cluster_grid none "$WINDOWS"
    busy_on
    handoff_grid busy 0
    cluster_grid busy 0
    busy_off
  done

  # An idle cluster: heartbeats only, to show what each window costs when nothing is written.
  for rep in $(seq "$REPS"); do
    for w in $WINDOWS; do
      row idle.jsonl none cluster --window-us "$w" --clients 0 --warmup-s 1 --secs 10
    done
  done

  # Gaps of 0.5 to 2 ms, where a VM's wake-up time can jump; twice the repetitions, alternating
  # no window and a 100 µs window.
  for rep in $(seq $((REPS * 2))); do
    for g in 500 1000 2000; do
      for w in 0 100; do
        row long_gaps.jsonl none handoff --window-us "$w" --gap-us "$g" --samples 1000
      done
    done
  done
fi

if has_part net-delay; then
  for rep in $(seq "$REPS"); do
    echo "== net-delay rep $rep $(date -u +%T)" >&2
    for c in 1 16; do
      for d in $NET_DELAYS; do
        for w in $NET_WINDOWS; do
          row net_delay.jsonl none cluster --window-us "$w" --net-delay-us "$d" --clients "$c" \
            --warmup-s 2 --secs 10
        done
      done
    done
  done
fi
if has_part sqpoll; then
  for rep in $(seq "$REPS"); do
    echo "== sqpoll rep $rep $(date -u +%T)" >&2
    for s in 0 $SQPOLL_IDLE_MS; do
      for w in 0 50; do
        for g in 5 20 200 1000; do
          row sqpoll.jsonl none handoff --window-us "$w" --sqpoll-idle-ms "$s" --gap-us "$g" --samples 2000
        done
      done
    done
    for c in 1 16; do
      for d in 0 20; do
        for s in 0 $SQPOLL_IDLE_MS; do
          for w in 0 50; do
            row sqpoll.jsonl none cluster --window-us "$w" --sqpoll-idle-ms "$s" --net-delay-us "$d" \
              --clients "$c" --warmup-s 2 --secs 10
          done
        done
      done
    done
  done
fi
echo "== done $(date -u +%T)" >&2
