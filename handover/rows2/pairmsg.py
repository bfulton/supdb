"""The message that has a row machine compare two commits' engines: pairmsg.py NN OLD NEW numbered|ids FOLDER [ROUNDS]"""
import sys
nn,old,new,keys,folder=sys.argv[1:6]; rounds=int(sys.argv[6]) if len(sys.argv)>6 else 4
assert len(old)==40 and len(new)==40 and keys in('numbered','ids')
seq=' '.join(str(i) for i in range(1,rounds+1))
print(f"""A comparison to run on this machine: two commits of the engine against each other. Nothing of it is a row, and nothing goes to any branch but your own. Work in /home/user/supdb.

1. Check that no bench process of yours runs and that 8 GB of disk are free (if not, say so and stop). As root: mount -o remount,barrier=1 / (needed again after any restart). Tell me the model name of the processor.
2. git fetch origin claude/determined-curie-j7q6l7. git status must show a clean tree (untracked target folders aside). Then sh scripts/deps.sh, which ends with "all deps ready".
3. mkdir -p /tmp/engpair. Then for each of the two commits, one after the other:
   git switch --detach {old} && (cd bench && cargo build --release --bin bench) && cp bench/target/release/bench /tmp/engpair/bench-old
   git switch --detach {new} && (cd bench && cargo build --release --bin bench) && cp bench/target/release/bench /tmp/engpair/bench-new
   cmp /tmp/engpair/bench-old /tmp/engpair/bench-new must say that they differ. If it does not, stop and tell me.
4. Save the script below as /tmp/engpair/run.sh and start it detached: setsid nohup bash /tmp/engpair/run.sh > /tmp/engpair/err 2>&1 &

SCRIPT:
#!/bin/bash
set -u
R=/home/user/supdb/bench; W=/tmp/engpair; mkdir -p $W/tmp $W/out; cd $R
for i in {seq}; do
  V="old new"; [ $((i % 2)) = 0 ] && V="new old"
  for v in $V; do
    TMPDIR=$W/tmp $W/bench-$v run --scale full --keys {keys} --arms supdb-heldpartinplace,supdb-nosync,supdb --bottom 10000 --top 1000000 --reps 1 --out $W/out/$v-$i > $W/out/$v-$i.log 2>&1
    echo "$v $i exit $? $(date -u +%T)" >> $W/progress
  done
done
echo ALLDONE >> $W/progress

An exit that is not 0 is a result, not a fault: do not repeat it. Run nothing else on the machine while the script runs. After round 2's two lines are in the progress file, and again when it says ALLDONE, copy the out folder and the progress file into the folder named below on your own branch (claude/final2-row-{nn}: switch to it only for the commit, in a separate worktree, so the tree the script uses is not touched), commit, push, and message me the commit and the progress lines. No pull request. Look at it about every 8 minutes and do nothing else in between.

Folder: {folder}/""")
