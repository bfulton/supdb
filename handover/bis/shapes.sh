#!/bin/bash
# shapes.sh: the scans after a full rewrite under 1 GiB, each run's value on its own (one pair a run, two sittings).
# Two shapes: as many point reads before a burst as the store has keys (div 1), and a tenth of them, as a limited row has (div 10).
set -u
cd ${TREE:-/tmp/pairx/tree}/bench || exit 1
export BIN=${BIN:-/tmp/pairx/bench} OUT=${OUT:-/tmp/pairx/shapes} TMPDIR=${TMPDIR:-/tmp/pairx/tmp}
OLD=${OLD:-supdb-010} NEW=${NEW:-supdb-020} MAIN=${MAIN:-supdb-15b5e3a39} SIZE=${SIZE:-3000000} BOUND=${BOUND:-1073741824} N=${N:-12} M=${M:-6}
mkdir -p $OUT $TMPDIR; PROG=$OUT.progress
go() { n=$1; shift; NAME=$n sh scripts/pair.sh "$@" > /dev/null 2>> $OUT/pair.err; r=$?; echo "$n exit $r $(date -u +%T)" >> $PROG; }
for i in $(seq 1 $N); do go main1-r$i $MAIN $NEW $SIZE --bound $BOUND --reps 1 --passes lag; done
for i in $(seq 1 $M); do go main10-r$i $MAIN $NEW $SIZE --bound $BOUND --reps 1 --passes lag --ops-div 10; done
for i in $(seq 1 $M); do go old10-r$i $OLD $NEW $SIZE --bound $BOUND --reps 1 --passes lag --ops-div 10; done
for i in $(seq 1 $M); do go main10ids-r$i $MAIN $NEW $SIZE --bound $BOUND --reps 1 --passes lag --ops-div 10 --keys ids; done
echo ALLDONE >> $PROG
