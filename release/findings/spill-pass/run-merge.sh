#!/bin/sh
# Rerun the merge probe on both sides under callgrind with --dump-instr=yes,
# the way scripts/cost.sh runs it (no toggle: merge counts the whole run),
# page cache dropped first, a TMPDIR of our own per side.
set -eu
D=${1:?usage: run-merge.sh DIR}
for side in ${SIDES:-base head}; do
  mkdir -p "$D/tmp-$side"
  sync; echo 1 > /proc/sys/vm/drop_caches
  date +%T.%N > "$D/$side.merge.time"
  TMPDIR="$D/tmp-$side" valgrind -v --tool=callgrind --dump-instr=yes \
    --callgrind-out-file="$D/$side.merge.out" \
    /tmp/supdb-cost/bin/$side/merge_walk 100000 4 1 > "$D/$side.merge.stdout" 2> "$D/$side.merge.vg"
  date +%T.%N >> "$D/$side.merge.time"
  rm -rf "$D/tmp-$side"
  (cd /tmp/supdb-cost/src 2>/dev/null || cd /; callgrind_annotate --auto=no --inclusive=no --threshold=100 "$D/$side.merge.out") > "$D/$side.merge.self"
done
