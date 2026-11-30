#!/bin/sh
# redrop-loop.sh BIN N LANES [ENV=VAL ...]: the lib test
# db::zfile::tests::pages_read_back_in_after_a_builds_drop_are_dropped_before_its_read_back
# N times in each of LANES lanes at once, each lane a TMPDIR of its own. BIN is
# the binary `cargo test --profile checked --lib --no-run` names. Prints each
# failure's words, the first three probe lines a lane whose count moved after
# the hook's read returned (SUPDB_PROBE_RA=1, with redrop-readahead-probe.diff
# applied), and a line a lane. Run it beside four `sh -c 'while :; do :; done'`.
BIN=$1; N=$2; LANES=$3; shift 3
EXTRA="$*"
ROOT=$(mktemp -d)
T=db::zfile::tests::pages_read_back_in_after_a_builds_drop_are_dropped_before_its_read_back
lane() {
  d=$ROOT/$1; mkdir -p "$d"; fail=0; moved=0; i=0
  while [ $i -lt "$N" ]; do
    i=$((i+1))
    if out=$(env TMPDIR="$d" $EXTRA RUST_BACKTRACE=0 "$BIN" --exact $T --nocapture 2>&1); then :; else
      fail=$((fail+1)); echo "$out" | grep "left the build" | head -1
    fi
    m=$(echo "$out" | grep "PROBE hook" | grep -v "microsecond: \[(0, Some([0-9]*))\]$" | head -1)
    if [ -n "$m" ]; then moved=$((moved+1)); [ $moved -le 3 ] && echo "$m"; fi
    rm -rf "$d"/supdb-* 2>/dev/null
  done
  echo "lane $1: $fail of $N failed; the count moved after the read in $moved"
}
p=0
while [ $p -lt "$LANES" ]; do
  p=$((p+1))
  lane $p &
done
wait
rm -rf "$ROOT"
