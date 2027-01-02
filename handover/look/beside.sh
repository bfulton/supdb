#!/bin/bash
# beside.sh COMMIT ROUNDS CELL...: scans beside a writer that writes every key again (beside_ids.rs), the cure of the slow scans on (x) and
# off (o), by turns, or the VARIANTS of another PATCH. A CELL is NAME:SCANNERS:LEN:REST_US:RATE:MIB, MIB the limit of a memory group of its
# own (0: none). Output in $W/out.
set -u
W=${W:-/tmp/beside}; KEYS=${KEYS:-3000000}; SHAPE=${SHAPE:-ids}; REPO=${REPO:-/home/user/supdb}; H=$(cd "$(dirname "$0")" && pwd); PATCH=${PATCH:-look3.patch}; VARIANTS=${VARIANTS:-x o}
mkdir -p $W/out; say() { echo "$(date -u +%T) $*" >> $W/progress; }
if [ ! -x $W/b ]; then
  [ -d $W/tree ] || git -C $REPO worktree add --detach $W/tree $1 > $W/build.log 2>&1 || { say "no worktree"; exit 2; }
  git -C $W/tree apply $H/$PATCH && cp $H/beside_ids.rs $W/tree/bench/examples/ || { say "the patch does not apply"; exit 2; }
  (cd $W/tree/bench && CARGO_TARGET_DIR=$W/target cargo build --release --no-default-features --example beside_ids) >> $W/build.log 2>&1 || { say "the build failed: $(tail -3 $W/build.log | tr '\n' ' ')"; exit 2; }
  cp $W/target/release/examples/beside_ids $W/b && for v in $VARIANTS; do ln -f $W/b $W/b.$v; done; say built
fi
rounds=$2; shift 2
P=/sys/fs/cgroup/memory$(awk -F: '$2=="memory"{print $3}' /proc/self/cgroup)
one() { # OUT PROGRAM MIB ARGS...
  local out=$1 p=$2 m=$3 g=; shift 3
  if [ $m != 0 ]; then g=$P/beside-$$-$RANDOM; mkdir $g && echo $((m << 20)) > $g/memory.limit_in_bytes || { echo "no group" > $out; return 1; }; fi
  if [ -n "$g" ]; then bash -c 'echo $$ > "$0/cgroup.procs" && exec timeout 300 "$@"' $g $p "$@" > $out 2>&1; else timeout 300 $p "$@" > $out 2>&1; fi
  local r=$?; echo "exit $r" >> $out
  [ -z "$g" ] || rmdir $g 2> /dev/null || { sleep 2; rmdir $g; }
  return $r
}
for i in $(seq 1 $rounds); do for c in "$@"; do
  IFS=: read -r name n len rest rate mib <<< "$c"; vs=$VARIANTS; [ $((i % 2)) = 0 ] && vs=$(echo $vs | tr ' ' '\n' | tac)
  for v in $vs; do one $W/out/$name-$v-$i.txt $W/b.$v $mib $KEYS $W/st $n $len $rest $rate $SHAPE 3 3; say "$name-$v-$i exit $?"; done
done; done
say ALLDONE
