#!/bin/bash
# paced.sh: three questions to the binary that holds 0.1.0, three of main's commits and the branch.
set -u
cd /tmp/pairx/tree/bench || exit 1
export BIN=/tmp/pairx/bench OUT=/tmp/pairx/paced TMPDIR=/tmp/pairx/tmp
mkdir -p $OUT $TMPDIR
go() { # NAME A B SIZE options...
  n=$1; shift
  NAME=$n sh scripts/pair.sh "$@"
  echo "$n $3 exit $? $(date -u +%T)" >> /tmp/pairx/paced.progress
}
# Absent keys after other work in the process: with which commit do they read slower?
for x in 020 15b5e3a39 60ed0fcf4 7e479bd4b; do go mixabsent-$x supdb-010-nosync supdb-$x-nosync 3000000 --reps 6 --passes mixes,read-absent; done
# Reads beside updates that come at a set rate.
for s in 100000 1000000 3000000; do go paced supdb-010-nosync supdb-020-nosync $s --reps 6 --passes beside-paced; done
go paced-sync supdb-010 supdb-020 1000000 --reps 6 --passes beside-paced
# The synced ordered load after other work in the process.
go loadafter-lag supdb-010 supdb-020 3000000 --reps 8 --passes load,lag
go loadafter-beside supdb-010 supdb-020 3000000 --reps 8 --passes load,beside
echo ALLDONE >> /tmp/pairx/paced.progress
