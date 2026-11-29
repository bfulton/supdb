#!/bin/sh
# Two builds of the suite alternated on the cells a shared table reaches:
# supdb-heldnoframes' threaded mixes (`--passes mixes-threaded`, threads-A
# and threads-RMW, zipf and uniform, at each thread count), 300,000 keys,
# three reps a run, ten runs of each binary a sitting, two sittings with
# the order swapped. Every SUPDB_ variable and glibc's two tunables unset,
# as `bench/scripts/pair.sh` does. Run it on an otherwise idle machine.
#
#   sh release/findings/unsafe/pair-shared.sh BASE_BENCH HEAD_BENCH OUT
#   python3 -I release/findings/unsafe/read-pair.py OUT [reps]
set -u
BASE=$1; HEAD=$2; OUT=$3
mkdir -p "$OUT"
for v in $(env | sed -n 's/^\(SUPDB_[A-Za-z0-9_]*\)=.*/\1/p'); do unset "$v"; done
unset GLIBC_TUNABLES MALLOC_ARENA_MAX
failed=0
run() {
  case $1 in base) bin=$BASE ;; head) bin=$HEAD ;; esac
  "$bin" run --scale quick --arms supdb-heldnoframes --passes mixes-threaded \
    --top 300000 --bottom 300000 --reps 3 --out "$OUT/$2-$3-$1" > "$OUT/$2-$3-$1.log" 2>&1 || {
    echo "run $1 $2 $3: exit $?" >&2
    failed=$((failed + 1))
  }
}
for i in 01 02 03 04 05 06 07 08 09 10; do run base 1 $i; run head 1 $i; done
for i in 01 02 03 04 05 06 07 08 09 10; do run head 2 $i; run base 2 $i; done
# A pairing with a run missing is no pairing: its verdict is this exit.
[ "$failed" = 0 ] || { echo "pair-shared: $failed runs failed" >&2; exit 1; }
echo done
