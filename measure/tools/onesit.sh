#!/bin/sh
# onesit.sh HERE TAG ARMS BOUND SIZE KEYS: one bounded sitting as bsit.sh's.
HERE=$1; TAG=$2; arms=$3; B=$4; SIZE=$5; K=$6
BASE=/home/user/base; OUT=$BASE/bsit; NAME="b$((B >> 20))m-$K-$SIZE"
T="$BASE/tmp/bsit-$NAME"; mkdir -p "$T"; TMPDIR="$(cd "$T" && pwd -P)"; export TMPDIR
UNSET="-u GLIBC_TUNABLES -u MALLOC_ARENA_MAX"
for v in $(env | sed -n 's/^\(SUPDB_[A-Za-z0-9_]*\)=.*/\1/p'); do UNSET="$UNSET -u $v"; done
PASSES=load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag
f="$OUT/$NAME-$TAG"
"$HERE/target/release/bench" stamp | cut -c1-40 > "$f.head"; echo "arms $arms" >> "$f.head"
echo "$NAME $TAG start $(date -u +%FT%TZ)" >> "$OUT/log"
sh "$HERE/scripts/room.sh" "$HERE/target/release/bench" 2>> "$f.room"
# shellcheck disable=SC2086
(cd "$HERE" && env $UNSET ./target/release/bench ab --arms "$arms" --size "$SIZE" --bound "$B" --ops-div 10 --reps 3 --keys "$K" --passes "$PASSES" --pairs ' ' > "$f.out" 2> "$f.err")
echo "$NAME $TAG exit $? end $(date -u +%FT%TZ)" >> "$OUT/log"
