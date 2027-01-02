#!/bin/bash
# container.sh OLD NEW CASE...: bench/examples/beside_scans.rs of two commits by turns, each run in a memory group of its own.
set -u
R=/home/user/supdb; W=/tmp/boxes; OLD=$1; NEW=$2; shift 2
mkdir -p $W/out $W/st
for c in $OLD $NEW; do
  [ -x $W/bs-$c ] && continue
  git -C $R checkout -q --detach $c || exit 1
  (cd $R/bench && cargo build --release --example beside_scans > $W/build-$c.log 2>&1) || { echo "$c not built"; tail -5 $W/build-$c.log; exit 1; }
  cp $R/bench/target/release/examples/beside_scans $W/bs-$c
done
sha256sum $W/bs-*; grep -m1 'model name' /proc/cpuinfo; grep ' / ' /proc/mounts
P=/sys/fs/cgroup/memory$(awk -F: '$2=="memory"{print $3}' /proc/self/cgroup)
one() { # NAME COMMIT MIB ARGS...: one run; MIB 0 is no group
  n=$1; c=$2; m=$3; shift 3; rm -rf /tmp/boxes/st; mkdir -p $W/st; f=$W/out/$n-$c; G=""
  if [ $m != 0 ]; then G=$P/box-$$-$RANDOM; mkdir $G && echo $((m << 20)) > $G/memory.limit_in_bytes || { echo "no group"; exit 1; }; fi
  echo "## $n $c $(date -u +%T)" >> $f.txt
  if [ -n "$G" ]; then bash -c 'echo $$ > "$0/cgroup.procs" && exec timeout 600 "$@"' $G "$W/bs-$c" "$@" >> $f.txt 2> $W/err; else timeout 600 $W/bs-$c "$@" >> $f.txt 2> $W/err; fi
  r=$?; echo "exit $r $( [ -n "$G" ] && echo "peak $(( $(cat $G/memory.max_usage_in_bytes) >> 20 )) $(grep '^oom_kill ' $G/memory.oom_control)") last: $(tail -1 $W/err | cut -c1-160)" >> $f.txt
  if [ -n "$G" ]; then sleep 0.3; rmdir $G 2>/dev/null || { sleep 2; rmdir $G; }; fi
}
turns() { # RUNS NAME MIB ARGS...: the two commits by turns, the first one the other way round each time
  k=$1; n=$2; m=$3; shift 3
  for ((i = 0; i < k; i++)); do if ((i % 2)); then a=$NEW; b=$OLD; else a=$OLD; b=$NEW; fi; one $n $a $m "$@"; one $n $b $m "$@"; done
  echo "$n done $(date -u +%T)"
}
D=$W/st/db
for c in "$@"; do case $c in
  stated0) turns 24 stated0 276 writes 3000000 50 0 $D ;;
  stated128) turns 24 stated128 276 writes 3000000 50 128 $D ;;
  stated140) turns 24 stated140 276 writes 3000000 50 140 $D ;;
  passes) turns 24 passes 1024 passes 3000000 3 0 $D 1000 2 0 0 ;;
  load128) turns 6 load128 0 load 3000000 3 128 $D ;;
  small128) turns 24 small128 128 writes 300000 15 0 $D ;;
  small192) turns 24 small192 192 writes 300000 15 0 $D ;;
  smallpasses) turns 24 smallpasses 192 passes 300000 20 0 $D 1000 2 0 0 ;;
  *) echo "no case $c"; exit 1 ;;
esac; done
echo ALLDONE
