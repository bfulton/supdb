#!/bin/sh
# usage: loop.sh LOAD N [GROUP...]
#
# N whole runs of `sh scripts/check.sh GROUP...` (default: test stride) on
# $TREE, one after another, beside LOAD busy loops (0, 2, 4: one core
# each). Each run has a TMPDIR of its own under $HUNT_OUT, emptied before
# it; its log is $HUNT_OUT/logs/load$LOAD-run$r.log and its line in
# $HUNT_OUT/logs/summary.txt says the check's exit and its failure lines.
# A file $HUNT_OUT/STOP stops the loop before its next run. Exits 0 when
# every run's check exited 0, 1 otherwise. Paths: env.sh.
set -u
. "$(dirname "$0")/env.sh"
hunt_paths
[ $# -ge 2 ] || { echo "usage: loop.sh LOAD N [GROUP...]" >&2; exit 2; }
LOAD=$1
N=$2
shift 2
[ $# -gt 0 ] || set -- test stride
cd "$TREE" || exit 2
mkdir -p "$HUNT_OUT/logs" "$HUNT_OUT/tmp"
pids=""
i=0
while [ "$i" -lt "$LOAD" ]; do
  sh -c 'while :; do :; done' &
  pids="$pids $!"
  i=$((i + 1))
done
trap 'kill $pids 2>/dev/null' EXIT
trap 'exit 130' INT TERM
red=0
r=1
while [ "$r" -le "$N" ] && [ ! -e "$HUNT_OUT/STOP" ]; do
  TMPDIR=$(cd "$HUNT_OUT/tmp" && pwd -P)
  export TMPDIR
  rm -rf "$TMPDIR"/supdb-* 2>/dev/null
  log=$HUNT_OUT/logs/load$LOAD-run$r.log
  start=$(date -u +%FT%TZ)
  sh scripts/check.sh "$@" >"$log" 2>&1
  rc=$?
  end=$(date -u +%FT%TZ)
  fails=$(grep -E '^test .* FAILED$|^---- |panicked at|test result: FAILED' "$log" | grep -c .)
  echo "load=$LOAD run=$r groups=$* head=$(git rev-parse --short HEAD) start=$start end=$end rc=$rc fail_lines=$fails last=$(tail -n 1 "$log")" \
    >>"$HUNT_OUT/logs/summary.txt"
  [ "$rc" = 0 ] || red=1
  r=$((r + 1))
done
rm -rf "$HUNT_OUT/tmp"/supdb-* 2>/dev/null
exit $red
