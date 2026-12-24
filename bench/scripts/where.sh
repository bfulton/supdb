#!/bin/sh
# where.sh BASE: on one processor alone (WHERE_CPU, a part of its name), where
# a load by put that never syncs spends its time on the base's engine and on
# the head's (where_load.py). Any other machine ends at once.
set -eu
cd "$(dirname "$0")/.."
cpu=$(sed -n 's/^model name[^:]*: *//p' /proc/cpuinfo | sort -u | head -1)
echo "where: on $cpu"
case "$cpu" in *"${WHERE_CPU:-7763}"*) ;; *) exit 0 ;; esac
PERF_BASE=$1 sh scripts/duet.sh all supdb-ingest:load-put:30000 supdb-ingest:load-put:100000 ||
  echo "where: the duet ended with $?"
command -v strace > /dev/null || sh ../scripts/apt.sh strace
base=$(ls -d target-duet/bin/base-* | head -1)
python3 -I scripts/where_load.py "$PWD/$base" "$PWD/target-duet/bin/head" 40 30000
python3 -I scripts/where_load.py "$PWD/$base" "$PWD/target-duet/bin/head" 20 100000
