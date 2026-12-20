#!/usr/bin/env bash
# Install the system librocksdb that the RocksDB crates link, as CI jobs do on Ubuntu 24.04.
#
# Read only Ubuntu's own apt sources. The runner image adds third-party sources, and one that
# fails, as packages.microsoft.com did on 2026-12-14, fails a plain `apt-get update`.
# Retry the whole install, because an Ubuntu mirror can fail too.

set -euo pipefail

apt_opts=(
    -o Dir::Etc::sourcelist=sources.list.d/ubuntu.sources
    -o Dir::Etc::sourceparts=-
    -o APT::Get::List-Cleanup=0
    -o Acquire::Retries=3
)

for attempt in 1 2 3; do
    if sudo apt-get "${apt_opts[@]}" update && sudo apt-get "${apt_opts[@]}" install -y librocksdb-dev; then
        exit 0
    fi
    echo "install-system-rocksdb: attempt $attempt failed" >&2
    sleep 10
done
exit 1
