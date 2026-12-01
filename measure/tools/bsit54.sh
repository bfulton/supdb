#!/bin/sh
# bsit.sh BOUND SIZE KEYS: the bounded comparison with the freeze by
# alternated sittings. Each sitting is pair.sh's (room above the bound
# first, the SUPDB_ variables and glibc's tunables scrubbed, then
# `bench ab` of the default arm beside the bounded roster's LMDB with the
# bounded row's passes), taken with the head's binary (H) and C0's (C) by
# turns, the arms' order turned between a binary's two sittings:
#   H supdb,lmdb-nordahead / C supdb,lmdb-nordahead / C lmdb-nordahead,supdb / H lmdb-nordahead,supdb
# A sitting whose table is whole is kept (as RESUME=1).
B=$1; SIZE=$2; K=$3
BASE=/home/user/base; OUT=$BASE/bsit; mkdir -p "$OUT"
NAME="f-b$((B >> 20))m-$K-$SIZE"
T="$BASE/tmp/bsit-$NAME"; mkdir -p "$T"; TMPDIR="$(cd "$T" && pwd -P)"; export TMPDIR
UNSET="-u GLIBC_TUNABLES -u MALLOC_ARENA_MAX"
for v in $(env | sed -n 's/^\(SUPDB_[A-Za-z0-9_]*\)=.*/\1/p'); do UNSET="$UNSET -u $v"; done
PASSES=load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag
for step in H1 C1 C2 H2; do
  case $step in H*) HERE=/home/user/h54/bench ;; C*) HERE=/home/user/c0/bench ;; esac
  case $step in *1) arms=supdb,lmdb-nordahead ;; *2) arms=lmdb-nordahead,supdb ;; esac
  f="$OUT/$NAME-$step"
  if grep -q ' quantities: ' "$f.out" 2>/dev/null; then echo "$NAME $step kept" >> "$OUT/log"; continue; fi
  "$HERE/target/release/bench" stamp | cut -c1-40 > "$f.head"; echo "arms $arms" >> "$f.head"
  echo "$NAME $step start $(date -u +%FT%TZ)" >> "$OUT/log"
  sh "$HERE/scripts/room.sh" "$HERE/target/release/bench" 2>> "$f.room"
  # shellcheck disable=SC2086
  (cd "$HERE" && env $UNSET ./target/release/bench ab --arms "$arms" --size "$SIZE" --bound "$B" --ops-div 10 --reps 3 --keys "$K" --passes "$PASSES" --pairs ' ' > "$f.out" 2> "$f.err")
  echo "$NAME $step exit $? end $(date -u +%FT%TZ)" >> "$OUT/log"
done
echo "$NAME DONE" >> "$OUT/log"
