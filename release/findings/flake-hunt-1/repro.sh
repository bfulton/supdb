#!/bin/sh
# usage: repro.sh NAME BIN TEST ROUNDS N [ENV=VAL...]
#
# N copies of one test (`BIN --exact TEST`, under the ENV=VAL given) at
# once, round after round, beside a gate run of $TREE: for ROUNDS rounds
# or until the gate ends, whichever is later. Each copy has a TMPDIR of
# its own and runs under stalldump.sh, which dumps its threads if it
# still runs after STALL_SECS (default 45). Everything goes to
# $HUNT_OUT/repro/NAME: the gate's log, each copy's r<round>-<copy>.log
# (and .threads, .gdb), and summary.txt, a line a copy.
#
#   GATE_GROUPS  the groups the gate runs (default: test stride; `none`
#                runs the copies with no gate beside them)
#   GATE_TMP     the gate's TMPDIR (default: $HUNT_OUT/repro/NAME/gate-tmp)
#
# Exits 0 when every copy and the gate exited 0, 1 otherwise. Paths:
# env.sh. BIN is taken as given: build it from the same tree.
set -u
. "$(dirname "$0")/env.sh"
hunt_paths
[ $# -ge 5 ] || { echo "usage: repro.sh NAME BIN TEST ROUNDS N [ENV=VAL...]" >&2; exit 2; }
NAME=$1
BIN=$2
T=$3
ROUNDS=$4
N=$5
shift 5
[ -x "$BIN" ] || { echo "repro: $BIN is not an executable" >&2; exit 2; }
D=$HUNT_OUT/repro/$NAME
mkdir -p "$D"
stall=$(cd "$(dirname "$0")" && pwd -P)/stalldump.sh
gate=""
if [ "${GATE_GROUPS:-test stride}" != none ]; then
  gtmp=${GATE_TMP:-$D/gate-tmp}
  mkdir -p "$gtmp"
  gtmp=$(cd "$gtmp" && pwd -P)
  (
    cd "$TREE" || exit 2
    rm -rf "$gtmp"/supdb-*
    # shellcheck disable=SC2086 # the groups are words
    TMPDIR=$gtmp sh scripts/check.sh ${GATE_GROUPS:-test stride} >"$D/gate.log" 2>&1
    rc=$?
    echo "gate rc=$rc" >>"$D/gate.log"
    exit $rc
  ) &
  gate=$!
fi
red=0
r=1
while [ "$r" -le "$ROUNDS" ] || { [ -n "$gate" ] && kill -0 "$gate" 2>/dev/null; }; do
  pids=""
  i=1
  while [ "$i" -le "$N" ]; do
    t=$D/t$i
    mkdir -p "$t"
    t=$(cd "$t" && pwd -P)
    rm -rf "$t"/supdb-*
    env TMPDIR="$t" "$@" "$stall" "$D/r$r-$i" "${STALL_SECS:-45}" -- "$BIN" --exact "$T" &
    pids="$pids $!"
    i=$((i + 1))
  done
  # Every copy of the round waited for before the next round's removal
  # of its stores.
  for p in $pids; do
    wait "$p" || red=1
  done
  i=1
  while [ "$i" -le "$N" ]; do
    printf 'round %s copy %s: ' "$r" "$i"
    grep -E 'test result|watchdog|panicked at|rc=' "$D/r$r-$i.log" | tr '\n' ' '
    echo
    i=$((i + 1))
  done >>"$D/summary.txt"
  r=$((r + 1))
done
echo "rounds done $(date -u +%T)" >>"$D/summary.txt"
if [ -n "$gate" ]; then
  wait "$gate" || red=1
  echo "gate done $(date -u +%T): $(tail -n 2 "$D/gate.log" | tr '\n' ' ')" >>"$D/summary.txt"
fi
exit $red
