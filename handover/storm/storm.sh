#!/bin/bash
# storm.sh ROUNDS: a limited row's store over random ids, the engine as it is (a) and with main's rule for how long a store reads
# as near point reads (b), by turns, two stores a run, the store's counters read around each burst.
set -u
W=${W:-/tmp/storm}; SIZE=${SIZE:-3000000}; BOUND=${BOUND:-1073741824}; SHA=c3a1673fe311e25e441a7fb32b0b456c97d7ea63
mkdir -p $W/out $W/tmp; cd /home/user/supdb/bench || exit 2
if [ ! -x $W/b ]; then
  B=$(sh scripts/target.sh)/release/bench
  [ "$($B stamp | head -n1 | cut -c1-40)" = $SHA ] || { echo "the release binary is not of $SHA"; exit 2; }
  cp $B $W/a
  python3 - <<'P' || exit 2
p = "../src/db/db_log.rs"; s = open(p).read()
old = "        if said {\n            self.left = most;\n        } else if made > 0 {\n"
assert s.count(old) == 1
open(p, "w").write(s.replace(old, "        if said || made > 0 {\n            self.left = most;\n        } else if false {\n"))
P
  cargo build --release --bin bench > $W/build.log 2>&1; r=$?
  git checkout -- ../src/db/db_log.rs
  [ $r = 0 ] || { tail -5 $W/build.log; exit 2; }
  cp $B $W/b
fi
cmp -s $W/a $W/b && { echo "a and b are one program"; exit 2; }
for i in $(seq 1 $1); do
  order="a b"; [ $((i % 2)) = 0 ] && order="b a"
  for v in $order; do
    SUPDB_LAG_COUNTERS=1 TMPDIR=$W/tmp $W/$v ab --arms supdb,supdb --size $SIZE --keys ids --bound $BOUND --reps 1 --passes lag --ops-div 10 > $W/out/$v-$i.out 2> $W/out/$v-$i.err
    echo "$v-$i exit $? $(date -u +%T)" >> $W/progress
  done
done
echo ALLDONE >> $W/progress
