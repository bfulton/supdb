#!/bin/sh
# gate.sh WORKTREE OUTDIR: the whole gate, group by group, then the fuzz past
# the gate's ranges under both switches, each with OUTDIR/tmp as its TMPDIR;
# OUTDIR/steps has a line a start and a line an exit, and "done" last.
W=$1; G=$2
mkdir -p "$G/tmp"; cd "$W" || exit 1
for g in build test stride onefile lint wasm bench lists; do
  echo "gate $g start $(date -u +%FT%TZ)" >> "$G/steps"
  TMPDIR=$G/tmp sh scripts/check.sh $g > "$G/gate-$g.log" 2>&1
  echo "gate $g exit $? $(date -u +%FT%TZ)" >> "$G/steps"
  rm -rf "$G"/tmp/supdb-* 2>/dev/null
done
for v in ZFUZZ_CIPHER ZFUZZ_ONEFILE; do
  echo "fuzz $v start $(date -u +%FT%TZ)" >> "$G/steps"
  env TMPDIR=$G/tmp $v=1 ZFUZZ_FROM=24 ZFUZZ_TO=524 cargo test --profile checked --test fuzz fuzz_range -- --exact --nocapture > "$G/fuzz-$v.log" 2>&1
  echo "fuzz $v exit $? $(date -u +%FT%TZ)" >> "$G/steps"
done
echo "done $(date -u +%FT%TZ)" >> "$G/steps"
