#!/bin/sh
# usage: loop.sh LIB TEST ROUNDS PAR LOGDIR [extra env]
LIB=$1; T=$2; R=$3; P=$4; L=$5
mkdir -p $L
for r in $(seq 1 $R); do
  for p in $(seq 1 $P); do
    d=/tmp/claude-0/t/r$r-$p; mkdir -p $d
    (TMPDIR=$d $LIB --exact $T --nocapture > $L/r$r-$p.log 2>&1; echo "exit $?" >> $L/r$r-$p.log; rm -rf $d) &
  done
  wait
done
grep -l "exit [^0]" $L/*.log | wc -l
