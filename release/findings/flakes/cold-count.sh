#!/bin/sh
# coldcount.sh BIN OUTDIR LANES ROUNDS: LANES copies at once of the resume
# tests' run (supdb,lmdb at ten thousand keys, a process a pass), ROUNDS
# times; then the count of cold cells, of those taken again, and of runs
# that failed.
BIN=$1; OUT=$2; LANES=$3; ROUNDS=$4
mkdir -p "$OUT"
r=1
while [ "$r" -le "$ROUNDS" ]; do
  l=1
  while [ "$l" -le "$LANES" ]; do
    d="$OUT/r$r-l$l"; mkdir -p "$d/tmp" "$d/out"
    ( TMPDIR="$d/tmp" "$BIN" run --scale quick --top 10000 --reps 1 --arms supdb,lmdb \
        --fresh-process --out "$d/out" > "$d/stdout" 2> "$d/stderr"; echo $? > "$d/status" ) &
    l=$((l+1))
  done
  wait
  r=$((r+1))
done
cells=$(cat "$OUT"/*/stderr | grep -c '^coldread .*cold slower in')
again=$(cat "$OUT"/*/stderr | grep -c '^coldread .*taken again')
red=$(grep -L '^0$' "$OUT"/*/status | wc -l)
echo "lanes $LANES rounds $ROUNDS: cold cells $cells, taken again $again, runs failed $red"
