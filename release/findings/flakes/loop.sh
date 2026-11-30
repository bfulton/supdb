#!/bin/sh
# loop.sh BIN TEST N LANES [ENV=VAL ...]: one test of a test binary N times in
# each of LANES lanes at once, each lane a TMPDIR of its own under ROOT.
# Prints each failure's panic line and the two after it, and a line a lane.
BIN=$1; T=$2; N=$3; LANES=$4; shift 4
EXTRA="$*"
ROOT=${LOOP_ROOT:-$(mktemp -d)}
lane() {
  d=$ROOT/lane$1; mkdir -p "$d"; fail=0; i=0
  while [ $i -lt "$N" ]; do
    i=$((i+1))
    if out=$(env TMPDIR="$d" $EXTRA RUST_BACKTRACE=0 "$BIN" --exact "$T" 2>&1); then :; else
      fail=$((fail+1)); echo "lane $1 run $i:"; echo "$out" | grep -A 3 "panicked at" | cut -c1-1500 | head -8
    fi
    rm -rf "$d"/supdb-* 2>/dev/null
  done
  echo "lane $1: $fail of $N failed"
}
p=0
while [ $p -lt "$LANES" ]; do
  p=$((p+1))
  lane $p &
done
wait
