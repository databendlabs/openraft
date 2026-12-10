#!/bin/bash
# After run-2648.sh: probe netem again, run the C6 control, analyze the grid and the control, and
# compress the raw per-run output.
set -u
O=/mnt/nvme3/r2648
for delay in 100 500; do
    ~/netem.sh on $delay >/dev/null
    for n in 1 2 3; do ~/echo_probe 42999 5000 1000 > $O/echo-d$delay-post-$n.txt; done
done
~/netem.sh off >/dev/null
for n in 1 2; do ~/echo_probe 42999 5000 1000 > $O/echo-d0-post-$n.txt; done

# Control: the one-client rows of both delays, flush wait 0, with C6 disabled on every CPU.
for f in /sys/devices/system/cpu/cpu*/cpuidle/state*/name; do
    [ "$(cat "$f")" = C6 ] && echo 1 | sudo tee "${f%/name}/disable" >/dev/null
done
echo "C6 disabled on $(grep -l 1 /sys/devices/system/cpu/cpu*/cpuidle/state*/disable | wc -l) CPUs"
sed -e "s/for wait in 0 default; do/for wait in 0; do/" -e "s/for clients in 1 16 256; do/for clients in 1; do/" \
    ~/run-2648.sh > ~/run-2648-noc6.sh
chmod +x ~/run-2648-noc6.sh
~/run-2648-noc6.sh /mnt/nvme3/r2648-noc6 ~/rates.txt 3 > /mnt/nvme3/r2648-noc6.log 2>&1
for f in /sys/devices/system/cpu/cpu*/cpuidle/state*/name; do
    [ "$(cat "$f")" = C6 ] && echo 0 | sudo tee "${f%/name}/disable" >/dev/null
done
echo "C6 enabled again; control: $(grep -c ' w/s ' /mnt/nvme3/r2648-noc6.log) runs"
for d in /mnt/nvme3/r2648-noc6/*-trace; do echo "$d: $(head -1 $d/write-trace.md)"; done
head -1 $O/echo-*.txt
for dir in $O /mnt/nvme3/r2648-noc6; do
    python3 ~/analyze_2648.py $dir --json $dir/analysis.json > $dir/tables.md 2> $dir/analysis.err
    echo "analysis of $dir exit $?"; grep -v '^<!-- missing' $dir/analysis.err
done
for dir in $O /mnt/nvme3/r2648-noc6; do
    (cd $dir && find . -name history.jsonl -o -name write-trace-summary.json | xargs -P 16 -n 1 zstd -q -T1 --rm)
done
du -sh $O /mnt/nvme3/r2648-noc6
echo "post done"
