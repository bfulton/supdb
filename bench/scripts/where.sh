#!/bin/sh
# where.sh BASE: on one processor alone (WHERE_CPU, a part of its name), where
# a scan behind a full rewrite spends its time on the base's engine and on the
# head's (where_scan.py). Any other machine ends at once.
set -eu
cd "$(dirname "$0")/.."
cpu=$(sed -n 's/^model name[^:]*: *//p' /proc/cpuinfo | sort -u | head -1)
echo "where: on $cpu"
case "$cpu" in *"${WHERE_CPU:-9V45}"*) ;; *) exit 0 ;; esac
PERF_BASE=$1 sh scripts/duet.sh all supdb-nosnap:lag:10000 || echo "where: the duet ended with $?"
sh ../scripts/apt.sh linux-tools-common "linux-tools-$(uname -r)" ||
  sh ../scripts/apt.sh linux-tools-azure || sh ../scripts/apt.sh linux-tools-generic || true
perf=$(ls /usr/lib/linux-tools*/perf /usr/lib/linux-tools/*/perf 2> /dev/null | tail -1)
echo "where: $perf on $(uname -r)"
sudo sysctl -q -w kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0 || true
"$perf" stat -e cycles:u,instructions:u,L1-dcache-load-misses:u -- true 2>&1 | sed 's/^/where: /' || true
base=$(ls -d target-duet/bin/base-* | head -1)
for arm in supdb-nosnap supdb-noadvice; do
  echo "where: == $arm"
  python3 -I scripts/where_scan.py "$perf" "$PWD/$base" "$PWD/target-duet/bin/head" 8 "$arm" 1500
done
