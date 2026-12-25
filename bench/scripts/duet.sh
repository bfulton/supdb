#!/bin/sh
# A measurement and not the duet: the parts of the time from a flush's answer
# to the publish for readers, and the reads the table answered meanwhile.
set -eu
cd "$(dirname "$0")/.."
cargo build --release --no-default-features --bin bench 2>&1 | tail -2
t=$(sh scripts/target.sh "$(pwd -P)")
TMPDIR=$(cd "${TMPDIR:-/tmp}" && pwd -P); export TMPDIR
lscpu | grep "Model name"; df -T "$TMPDIR" | tail -1; grep " / " /proc/mounts
for n in 10000 30000 100000 300000; do for v in A=1 MARKS_SPLIT=1 PROTO=1; do
  echo "== $n $v"; python3 scripts/marks.py "$t/release/bench" "$n" 9 "$v"
done; done
