#!/bin/bash
# look.sh "CASE=ROUNDS..." VARIANT...: stores of 3M keys under a limit, a burst of rewrites behind reads by key and then scans, one
# program run under several names by turns (its extension's letters choose what it does), two stores a run, its counters printed.
# A case is i or n (random ids, consecutive numbers) and the limit: 100 (1 GiB), 125 (1.25 GiB), 000 (none).
set -u
W=${W:-/tmp/look}; SIZE=${SIZE:-3000000}; ARM=${ARM:-supdb}; REPO=${REPO:-/home/user/supdb}
mkdir -p $W/out $W/tmp; cd $REPO/bench || exit 2
if [ ! -x $W/x ]; then
  git -C $REPO apply $W/look.patch || { echo "the patch does not apply"; exit 2; }
  cargo build --release --bin bench > $W/build.log 2>&1; r=$?
  git -C $REPO apply -R $W/look.patch
  [ $r = 0 ] || { tail -5 $W/build.log; exit 2; }
  cp $(sh scripts/target.sh)/release/bench $W/x
fi
cases=$1; shift
for v in "$@"; do [ -e $W/x.$v ] || ln $W/x $W/x.$v || exit 2; done
n=$#; most=0
for c in $cases; do k=${c#*=}; [ $k -gt $most ] && most=$k; done
for i in $(seq 1 $most); do
  for c in $cases; do
    [ $i -le ${c#*=} ] || continue
    c=${c%%=*}; keys=ids; [ ${c%???} = n ] && keys=numbered
    case ${c#?} in 100) b="--bound 1073741824 --ops-div 10";; 125) b="--bound 1342177280 --ops-div 10";; 000) b="--ops-div 10 --fresh-process";; *) echo "no case $c"; exit 2;; esac
    for j in $(seq 0 $((n - 1))); do
      k=$(( (i - 1 + j) % n + 1 )); v=${!k}
      ZZ_LOOK=1 SUPDB_LAG_COUNTERS=1 TMPDIR=$W/tmp $W/x.$v ab --arms $ARM,$ARM --size $SIZE --keys $keys $b --reps 1 --passes lag > $W/out/$c-$v-$i.out 2> $W/out/$c-$v-$i.err
      echo "$c-$v-$i exit $? $(date -u +%T)" >> $W/progress
    done
  done
done
echo ALLDONE >> $W/progress
