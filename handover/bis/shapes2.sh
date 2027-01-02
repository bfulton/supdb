#!/bin/bash
# shapes2.sh CASE=RUNS...: the sweep of small, tenth and whole rewrites in a limited row's shape (a tenth of the keys read by key
# before each), one pair a run, two sittings. Cases: n100 n125 i100 i125 (main v branch; consecutive numbers or ids, 1 or 1.25 GiB),
# o100 o125 p100 p125 (0.1.0 v branch, numbers or ids).
set -u
cd ${TREE:-/tmp/pairx/tree}/bench || exit 1
export BIN=${BIN:-/tmp/pairx/bench} OUT=${OUT:-/tmp/pairx/shapes2} TMPDIR=${TMPDIR:-/tmp/pairx/tmp}
OLD=${OLD:-supdb-010} NEW=${NEW:-supdb-020} MAIN=${MAIN:-supdb-15b5e3a39} SIZE=${SIZE:-3000000}
mkdir -p $OUT $TMPDIR; PROG=$OUT.progress
go() { n=$1; shift; NAME=$n sh scripts/pair.sh "$@" > /dev/null 2>> $OUT/pair.err; r=$?; echo "$n exit $r $(date -u +%T)" >> $PROG; }
for c in "$@"; do
  k=${c%%=*}; n=${c##*=}
  case $k in *100) b=1073741824;; *125) b=1342177280;; *) echo "no case $k" >> $PROG; exit 2;; esac
  case $k in n*|i*) a=$MAIN;; o*|p*) a=$OLD;; *) echo "no case $k" >> $PROG; exit 2;; esac
  case $k in i*|p*) ids="--keys ids";; *) ids="";; esac
  for i in $(seq 1 $n); do go $k-r$i $a $NEW $SIZE --bound ${BOUND:-$b} --reps 1 --passes lag --ops-div 10 $ids; done
done
echo ALLDONE >> $PROG
