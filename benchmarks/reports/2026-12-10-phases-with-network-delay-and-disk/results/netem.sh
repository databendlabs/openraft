#!/bin/bash
# Delay the Raft RPC traffic of process_profile.py's nodes on loopback with netem, both ways.
#
#   netem.sh on <delay_us> [port_base]   delay every packet to or from the nodes' Raft ports,
#                                        port_base + 1001 to 1003, and the echo probe's port,
#                                        port_base + 1999, by <delay_us> each way
#   netem.sh off                         remove it
#   netem.sh show                        print the qdiscs, filters and their counters
#
# Client and control traffic stays undelayed: a prio qdisc sends every packet to its band 4, a
# FIFO, unless a u32 filter on a Raft or probe port sends it to band 1, which holds the netem.
set -euo pipefail
dev=lo

case "${1:-}" in
on)
    delay=$2
    base=${3:-41000}
    sudo tc qdisc del dev $dev root 2>/dev/null || true
    sudo tc qdisc add dev $dev root handle 1: prio bands 4 priomap 3 3 3 3 3 3 3 3 3 3 3 3 3 3 3 3
    sudo tc qdisc add dev $dev parent 1:1 handle 10: netem delay "${delay}us" limit 100000
    for port in $((base + 1001)) $((base + 1002)) $((base + 1003)) $((base + 1999)); do
        for end in dport sport; do
            sudo tc filter add dev $dev parent 1: protocol ip prio 1 u32 match ip $end "$port" 0xffff flowid 1:1
        done
    done
    echo "netem ${delay}us each way on $dev, ports $((base + 1001))-$((base + 1003)) and $((base + 1999))"
    ;;
off)
    sudo tc qdisc del dev $dev root 2>/dev/null || true
    echo "netem off on $dev"
    ;;
show)
    tc -s qdisc show dev $dev
    tc filter show dev $dev
    ;;
*)
    echo "usage: $0 on <delay_us> [port_base] | off | show" >&2
    exit 2
    ;;
esac
