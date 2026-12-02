#!/bin/sh
# altpair2.sh NAME SIZE ARMS HEADDIR ORDER...: C0's enc binary (C) and the
# head's (H) alternated in the order given, each run
# `bench ab --arms ARMS --size SIZE --passes recover --reps 3 --pairs open_ms`.
name=$1; size=$2; arms=$3; head=$4; shift 4
B=/home/user/base; unset SUPDB_AWS_ACCESS_KEY SUPDB_AWS_SECRET_KEY
T="$B/tmp/$name"; mkdir -p "$T"; TMPDIR="$(cd "$T" && pwd -P)"; export TMPDIR
env | grep -E '^(SUPDB_|GLIBC_TUNABLES|MALLOC_ARENA_MAX|RUSTUP_TOOLCHAIN)' && exit 3
i=0
for who in "$@"; do
  i=$((i + 1))
  case $who in H) dir=$head ;; C) dir=/home/user/c0/bench ;; esac
  echo "run $i $who start $(date -u +%FT%TZ)" >> "$B/pairs2/$name.log"
  (cd "$dir" && ./target-enc/release/bench ab --arms "$arms" --size "$size" --passes recover --reps 3 --pairs 'open_ms' \
     > "$B/pairs2/$name-$i-$who.out" 2> "$B/pairs2/$name-$i-$who.err")
  echo "run $i $who exit $? end $(date -u +%FT%TZ)" >> "$B/pairs2/$name.log"
done
echo DONE >> "$B/pairs2/$name.log"
