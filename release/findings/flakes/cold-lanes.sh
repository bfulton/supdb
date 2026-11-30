#!/bin/sh
# lanes.sh BIN OUTDIR LANES ROUNDS: LANES copies of a test binary at once,
# each whole and with a temp directory of its own, ROUNDS times; then the
# count of copies that failed and the words of the cold cell's refusals.
BIN=$1; OUT=$2; LANES=$3; ROUNDS=$4
mkdir -p "$OUT"
r=1; red=0
while [ "$r" -le "$ROUNDS" ]; do
  l=1
  while [ "$l" -le "$LANES" ]; do
    mkdir -p "$OUT/tmp-$l"
    ( TMPDIR="$OUT/tmp-$l" RUST_BACKTRACE=0 "$BIN" > "$OUT/r$r-l$l.log" 2>&1; echo $? > "$OUT/r$r-l$l.status" ) &
    l=$((l+1))
  done
  wait
  r=$((r+1))
done
red=$(grep -L '^0$' "$OUT"/*.status | wc -l)
echo "lanes $LANES rounds $ROUNDS: $red of $((LANES*ROUNDS)) copies red; by the cold cell's words: $(grep -l 'cannot say its reads were cold' "$OUT"/*.log | wc -l)"
grep -h '^test .* FAILED' "$OUT"/*.log | sort | uniq -c
