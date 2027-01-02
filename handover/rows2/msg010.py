#!/usr/bin/env python3
"""msg010.py NN SHA PART [main]: the message that has machine NN compare 0.1.0, or main as it stood (15b5e3a39), with the commit SHA, one
part of three, each pass alone in its process: `synced`, `unsynced`, or `bounded` (3M keys under 1 and 1.25 GiB in a limited row's shape)."""
import hashlib, os, sys
nn, sha, part = sys.argv[1:4]
MAIN = '15b5e3a39'
main = sys.argv[4:] == ['main']
assert len(sha) == 40 and (main or not sys.argv[4:])
was = f'supdb-{MAIN}' if main else 'supdb-010'
name = f'main as it stood at {MAIN}' if main else '0.1.0'
where = 'handover-last-main' if main else 'handover-last'
S = os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + '/'
multi = open(S + 'bis/multi.py').read()
P = "load read read-absent read-threaded scan mixes mixes-scrambled ycsb lag beside"
go = {
 'synced': f'''for p in {P}; do
  for s in 10000 100000 1000000 3000000; do go sync-$p {was} supdb-020 $s --reps 6 --passes $p; done
  for s in 100000 3000000; do go syncids-$p {was} supdb-020 $s --reps 6 --passes $p --keys ids; done
done''',
 'unsynced': f'''for p in {P}; do
  for s in 10000 100000 1000000 3000000; do go nosync-$p {was}-nosync supdb-020-nosync $s --reps 6 --passes $p; done
  for s in 100000 3000000; do go nosyncids-$p {was}-nosync supdb-020-nosync $s --reps 6 --passes $p --keys ids; done
done''',
 'bounded': f'''L=load,read,read-absent,scan,mixes,ycsb,lag,beside
go b100 {was} supdb-020 3000000 --bound 1073741824 --reps 6 --passes $L --ops-div 10
go b100ids {was} supdb-020 3000000 --bound 1073741824 --reps 6 --passes $L --ops-div 10 --keys ids
go b125 {was} supdb-020 3000000 --bound 1342177280 --reps 6 --passes $L --ops-div 10
go b125ids {was} supdb-020 3000000 --bound 1342177280 --reps 6 --passes $L --ops-div 10 --keys ids''',
}[part]
run = f'''#!/bin/bash
set -u
cd /tmp/last/tree/bench || exit 1
export BIN=/tmp/last/bench OUT=/tmp/last/out TMPDIR=/tmp/last/tmp
mkdir -p $OUT $TMPDIR
go() {{ # NAME A B SIZE options...
  n=$1; shift
  NAME=$n sh scripts/pair.sh "$@" > /dev/null 2>> /tmp/last/pair.err
  echo "$n $3 exit $? $(date -u +%T)" >> /tmp/last/progress
}}
{go}
echo ALLDONE >> /tmp/last/progress
'''
h = lambda s: hashlib.sha256(s.encode()).hexdigest()
print(f"""{nn}: the release's engine beside {name}, the part "{part}", about two hours or three. Nothing else beside it. Start at once, no questions back unless something fails. Nothing of it is a row.

1. As root: mount -o remount,barrier=1 /   Then `grep ' / ' /proc/mounts` must show no nobarrier and no barrier=0. At least 6 GB of disk free. Note the processor's model name.
2. Write the two files below byte for byte (each ends with a newline after its last line) and check their sha256:
   /tmp/last/multi.py  {h(multi)}
   /tmp/last/run.sh    {h(run)}
3. Then, and stop and tell me if a step fails:
   cd /home/user/supdb && git fetch origin claude/clever-euler-xj90tz claude/final2-row-16 tag v0.1.0 15b5e3a3991de59cc7c42262ead0d9e74b1e9f5c && git switch --detach {sha}
   sh scripts/deps.sh     (ends with "all deps ready")
   git worktree add --detach /tmp/last/tree {sha}
   git show origin/claude/final2-row-16:handover-010/pair010.patch > /tmp/last/pair010.patch
   cd /tmp/last/tree && git apply /tmp/last/pair010.patch && python3 /tmp/last/multi.py{" " + MAIN if main else ""}
   cp -rn /home/user/supdb/bench/vendor/faster/. bench/vendor/faster/ ; cp -rn /home/user/supdb/bench/vendor/v0-engine/. bench/vendor/v0-engine/ ; mkdir -p bench/vendor/v0 && cp -rn /home/user/supdb/bench/vendor/v0/. bench/vendor/v0/
   cd bench && CARGO_TARGET_DIR=/home/user/supdb/bench/target cargo build --release --bin bench     (in the background, up to half an hour)
   cp /home/user/supdb/bench/target/release/bench /tmp/last/bench
4. setsid nohup bash /tmp/last/run.sh > /tmp/last/err 2>&1 &     Look at /tmp/last/progress every 20 minutes or so.
5. When it ends with ALLDONE: on your branch claude/final2-row-{nn} make {where}/ with out.tgz (tar czf {where}/out.tgz -C /tmp/last out), progress, pair.err, err and model.txt (the model and the line of / in /proc/mounts), commit, push, and answer "last {nn} {part}{" main" if main else ""} ALLDONE: commit ..., lines not exit 0: ...". An exit other than 0 is a result, not a fault: repeat nothing.

===== multi.py =====
{multi}===== end =====

===== run.sh =====
{run}===== end =====""")
