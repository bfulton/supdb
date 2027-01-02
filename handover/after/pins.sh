#!/bin/bash
# pins.sh OLD NEW: the runs behind the figures of handover/patches/pins-texts.py, from release builds of two commits of
# bench/examples/beside_scans.rs, each run in a memory group of its own where it has a limit. SCALE=1 divides the keys and the runs for
# a trial. Results: $W/out/CASE-COMMIT.txt, a "##" line, the program's line and an "exit" line a run.
set -u
R=${R:-/home/user/supdb}; W=${W:-/tmp/pins}; OLD=$1; NEW=$2; SCALE=${SCALE:-}
mkdir -p $W/out $W/st
for c in $OLD $NEW; do
  [ -x $W/bs-$c ] && continue
  git -C $R checkout -q --detach $c || exit 1
  (cd $R/bench && cargo build --release --example beside_scans > $W/build-$c.log 2>&1) || { echo "$c not built"; tail -5 $W/build-$c.log; exit 1; }
  cp $(cd $R/bench && sh scripts/target.sh)/release/examples/beside_scans $W/bs-$c || exit 1
done
sha256sum $W/bs-*; grep -m1 'model name' /proc/cpuinfo; grep ' / ' /proc/mounts
P=/sys/fs/cgroup/memory$(awk -F: '$2=="memory"{print $3}' /proc/self/cgroup)
one() { # NAME COMMIT MIB ARGS...: one run; MIB 0 is no group
  n=$1; c=$2; m=$3; shift 3; rm -rf $W/st; mkdir -p $W/st; f=$W/out/$n-$c; G=""
  if [ $m != 0 ]; then G=$P/pins-$$-$RANDOM; mkdir $G && echo $((m << 20)) > $G/memory.limit_in_bytes || { echo "no group"; exit 1; }; fi
  echo "## $n $c $(date -u +%T)" >> $f.txt
  if [ -n "$G" ]; then bash -c 'echo $$ > "$0/cgroup.procs" && exec timeout 600 "$@"' $G "$W/bs-$c" "$@" >> $f.txt 2> $W/err; else timeout 600 $W/bs-$c "$@" >> $f.txt 2> $W/err; fi
  r=$?; echo "exit $r $( [ -n "$G" ] && echo "peak $(( $(cat $G/memory.max_usage_in_bytes) >> 20 )) $(grep '^oom_kill ' $G/memory.oom_control)") last: $(tail -1 $W/err | cut -c1-160)" >> $f.txt
  if [ -n "$G" ]; then sleep 0.3; rmdir $G 2>/dev/null || { sleep 2; rmdir $G; }; fi
}
turns() { # RUNS NAME MIB ARGS...: the two commits by turns, the first one the other way round each time
  k=$1; n=$2; m=$3; shift 3
  for ((i = 0; i < k; i++)); do if ((i % 2)); then a=$NEW; b=$OLD; else a=$OLD; b=$NEW; fi; one $n $a $m "$@"; one $n $b $m "$@"; done
  echo "$n done $(date -u +%T)" | tee -a $W/progress
}
D=$W/st/db; few=300000; many=3000000; t=12; s=6; [ -n "$SCALE" ] && { few=30000; many=100000; t=1; s=1; }
turns $t passes192 192 passes $few 10 0 $D 1000 2 0 0
for ((i = 0; i < t; i++)); do one load192 $NEW 192 load $few 10 0 $D; one load128 $NEW 128 load $few 10 0 $D; done; echo "load done $(date -u +%T)" | tee -a $W/progress
turns $s stated128 0 load $many 3 128 $D
echo ALLDONE | tee -a $W/progress
