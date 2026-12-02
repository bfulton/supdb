#!/bin/sh
# inbin.sh TESTBIN OUTDIR N: the test binary whole, alone, N times, its
# runs' stderr kept; then its cold cells, those taken again, and reds.
BIN=$1; OUT=$2; N=$3
mkdir -p "$OUT/log" "$OUT/tmp"
i=1; red=0
while [ "$i" -le "$N" ]; do
  COLDLOG="$OUT/log" TMPDIR="$OUT/tmp" RUST_BACKTRACE=0 "$BIN" > "$OUT/run-$i.out" 2>&1 || red=$((red+1))
  i=$((i+1))
done
echo "$N runs: red $red; cold cells $(cat "$OUT"/log/err.* | grep -c '^coldread .*cold slower in'), taken again $(cat "$OUT"/log/err.* | grep -c '^coldread .*taken again'), refused $(cat "$OUT"/log/err.* | grep -c 'cannot say its reads were cold')"
cat "$OUT"/log/err.* | grep '^coldread' | sed 's/.*cold slower in \([0-9]*\) of.*/\1/' | sort -n | uniq -c | tr '\n' ' '; echo
