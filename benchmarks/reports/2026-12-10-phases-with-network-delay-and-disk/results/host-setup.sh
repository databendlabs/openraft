#!/bin/bash
# Prepare an Ubuntu 24.04 EC2 host for the openraft benchmarks; run as the `ubuntu` user.
# Formats every instance-store NVMe drive as ext4 and mounts it at /mnt/nvme0, /mnt/nvme1, ...;
# installs build tools, Rust and a free-threaded Python; clones openraft at $1 and builds the durable node.
# Usage: host-setup.sh <openraft commit>
set -euo pipefail
commit=$1

echo "== packages"
packages=(build-essential pkg-config libssl-dev git sysstat numactl linux-tools-common "linux-tools-$(uname -r)")
for try in 1 2 3 4 5; do
    sudo apt-get update -q -o Acquire::Retries=5 >/dev/null &&
        sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -q -o Acquire::Retries=5 "${packages[@]}" >/dev/null &&
        break
    [ $try = 5 ] && exit 1
    echo "apt failed, retry $try"; sleep 20
done
# process_profile.py's nodes listen on ports 41001 to 43003, inside the ephemeral range; an outgoing
# connection that took one of them first made a node fail to start with AddrInUse.
sudo sysctl -q -w net.ipv4.ip_local_reserved_ports=41000-43999
sudo modprobe sch_netem
lsmod | grep -q '^sch_netem' && echo "sch_netem loaded"

echo "== instance-store drives"
i=0
for disk in $(lsblk -dn -o NAME,MODEL | awk '/Instance Storage/ {print $1}' | sort -V); do
    mnt=/mnt/nvme$i
    if ! mountpoint -q "$mnt"; then
        sudo mkfs.ext4 -q -F -E lazy_itable_init=0,lazy_journal_init=0 "/dev/$disk"
        sudo mkdir -p "$mnt"
        sudo mount -o noatime "/dev/$disk" "$mnt"
        sudo chown ubuntu: "$mnt"
    fi
    echo "$disk -> $mnt"
    i=$((i + 1))
done

echo "== cpu"
lscpu | grep -E '^(Model name|Socket|Core|Thread|NUMA node)' || true
cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo "no cpufreq governor (virtualized)"

echo "== free-threaded Python 3.14t for the driver"
[ -x ~/.local/bin/uv ] || curl -LsSf https://astral.sh/uv/install.sh | sh >/dev/null 2>&1
~/.local/bin/uv python install -q 3.14t
"$(~/.local/bin/uv python find 3.14t)" -c 'import sys; assert not sys._is_gil_enabled(); print(sys.version)'

echo "== rust and openraft at $commit"
[ -x ~/.cargo/bin/rustup ] || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y -q --profile minimal --default-toolchain none
. ~/.cargo/env
[ -d ~/openraft ] || git clone -q https://github.com/databendlabs/openraft.git ~/openraft
cd ~/openraft
# A commit that only a pull request holds is fetched by its ID.
git fetch -q origin
git cat-file -e "$commit^{commit}" 2>/dev/null || git fetch -q origin "$commit"
git checkout -q "$commit"
rustup show active-toolchain || rustup toolchain install "$(cat rust-toolchain)" --profile minimal
cargo build -q --release --manifest-path benchmarks/durable/Cargo.toml
ls -l benchmarks/durable/target/release/bench-durable-node
# The echo probe that run-2648.sh runs; rustc takes the repository's toolchain.
rustc -O --edition 2021 ~/echo_probe.rs -o ~/echo_probe
echo "== setup done"
