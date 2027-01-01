#!/bin/sh
# The pairings in order a, c, b, d. Stops before a pairing once it is 23:00 UTC.
cd /tmp/pair010/tree/bench || exit 1
export BIN=/tmp/pair010/target/release/bench OUT=/tmp/pair010/out
P=load,read,read-absent,read-threaded,scan,mixes,mixes-scrambled,ycsb,lag,beside
go() { # NAME B-suffix SIZE options...
  name=$1; sfx=$2; size=$3; shift 3
  [ "$(date -u +%H)" -ge 23 ] && { echo "STOP before $name $size: past 23:00 UTC"; exit 0; }
  echo "BEGIN $name $size $(date -u +%T)"
  NAME=$name sh scripts/pair.sh supdb-010$sfx supdb-020$sfx "$size" "$@"
  echo "END $name $size rc=$? $(date -u +%T)"
}
for s in 10000 100000 1000000 3000000; do go a-sync "" $s --reps 6 --passes $P; done
for s in 10000 100000 1000000 3000000; do go c-nosync -nosync $s --reps 6 --passes $P; done
for s in 100000 3000000; do go b-sync-ids "" $s --reps 6 --passes $P --keys ids; done
for s in 100000 3000000; do go c-nosync-ids -nosync $s --reps 6 --passes $P --keys ids; done
go d-bound "" 3000000 --bound 1073741824 --reps 4 --passes load,read,lag,beside
go d-bound-ids "" 3000000 --bound 1073741824 --reps 4 --passes load,read,lag,beside --keys ids
echo "ALL DONE $(date -u +%T)"
