#!/bin/bash
# usage: qloop.sh BIN TEST ROUNDS PAR LOGDIR BUSY
B=$1; T=$2; R=$3; P=$4; L=$5; N=$6
mkdir -p $L
busy=()
for i in $(seq 1 $N); do (while :; do :; done) & busy+=($!); done
for r in $(seq 1 $R); do
  pids=()
  for p in $(seq 1 $P); do
    d=/tmp/claude-0/t/q$r-$p; mkdir -p $d
    (TMPDIR=$d RUST_BACKTRACE=0 qemu-aarch64-static -L /usr/aarch64-linux-gnu $B --exact $T --nocapture > $L/r$r-$p.log 2>&1; echo "exit $?" >> $L/r$r-$p.log; rm -rf $d) &
    pids+=($!)
  done
  wait "${pids[@]}"
done
kill "${busy[@]}" 2>/dev/null
echo "failed $(grep -l 'exit [^0]' $L/*.log | wc -l) probed $(grep -l 'PROBE close' $L/*.log | wc -l)"
