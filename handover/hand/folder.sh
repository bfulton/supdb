#!/bin/sh
# folder.sh NN FOLDER: a machine's whole hand-over folder, from its branch to $HAND/NN/FOLDER (HAND: /tmp/supdb-hand)
H=${HAND:-/tmp/supdb-hand}/$1
cd /home/user/supdb && git fetch -q origin claude/final2-row-$1 && mkdir -p $H && git archive origin/claude/final2-row-$1 $2 | tar -x -C $H && ls $H/$2
