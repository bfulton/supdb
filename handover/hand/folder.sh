#!/bin/sh
# folder.sh NN FOLDER: a machine's whole hand-over folder, from its branch to $HAND/NN/FOLDER (HAND: a folder off the tree, /tmp/supdb-hand where it is not set)
H=$(realpath -m "${HAND:-/tmp/supdb-hand}")/$1
case "$H" in /home/user/supdb/*) echo "HAND is inside the repository: $H"; exit 2;; esac
cd /home/user/supdb && git fetch -q origin claude/final2-row-$1 && mkdir -p $H && git archive origin/claude/final2-row-$1 $2 | tar -x -C $H && ls $H/$2
