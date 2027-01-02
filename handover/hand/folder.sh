#!/bin/sh
# folder.sh NN FOLDER: a machine's whole hand-over folder, to $S/hand/NN/FOLDER
cd /home/user/supdb && git fetch -q origin claude/final2-row-$1 && mkdir -p /tmp/claude-0/s/421441576544/scratchpad/hand/$1 && git archive origin/claude/final2-row-$1 $2 | tar -x -C /tmp/claude-0/s/421441576544/scratchpad/hand/$1 && ls /tmp/claude-0/s/421441576544/scratchpad/hand/$1/$2
