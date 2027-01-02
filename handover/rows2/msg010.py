#!/usr/bin/env python3
"""msg010.py NN SHA PART: the message that has machine NN compare the commit SHA with 0.1.0 and then with main as it stood (15b5e3a39),
both in one program, one part of three, each pass alone in its process: `synced`, `unsynced`, or `bounded` (3M keys under 1 and 1.25 GiB
in a limited row's shape)."""
import hashlib, os, sys
nn, sha, part = sys.argv[1:4]
MAIN = '15b5e3a39'
assert len(sha) == 40 and len(sys.argv) == 4
S = os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + '/'
multi = open(S + 'bis/multi.py').read()
P = "load read read-absent read-threaded scan mixes mixes-scrambled ycsb lag beside"
def go(was):
    return {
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
export BIN=/tmp/last/bench TMPDIR=/tmp/last/tmp
mkdir -p $TMPDIR /tmp/last/out /tmp/last/out-main
go() {{ # NAME A B SIZE options...
  n=$1; shift
  NAME=$n sh scripts/pair.sh "$@" > /dev/null 2>> /tmp/last/pair.err
  echo "$n $1 $3 exit $? $(date -u +%T)" >> /tmp/last/progress
}}
export OUT=/tmp/last/out
{go('supdb-010')}
echo FIRSTDONE >> /tmp/last/progress
export OUT=/tmp/last/out-main
{go('supdb-' + MAIN)}
echo ALLDONE >> /tmp/last/progress
'''
h = lambda s: hashlib.sha256(s.encode()).hexdigest()
print(f"""{nn}: the release's engine beside 0.1.0 and then beside main as it stood, the part "{part}", two or three hours for each of the two. Nothing else beside it on the machine. No change to the code, no pull request, no analysis. Start at once, no questions back unless something fails.

1. As root: mount -o remount,barrier=1 /   Then `grep ' / ' /proc/mounts` must show neither nobarrier nor barrier=0. Do this again after every restart of the machine. At least 12 GB of disk free (df -h /). Note the processor's model name (lscpu) and the number of processors, which must be 4.
2. Write the two files below byte for byte (each ends with a newline after its last line) and check their sha256:
   /tmp/last/multi.py  {h(multi)}
   /tmp/last/run.sh    {h(run)}
3. Then, and stop and tell me if a step fails:
   cd /home/user/supdb && git fetch origin claude/clever-euler-xj90tz tag v0.1.0 15b5e3a3991de59cc7c42262ead0d9e74b1e9f5c && git switch --detach {sha}
   sh scripts/deps.sh     (some minutes, in the background; it ends with "all deps ready")
   git worktree add --detach /tmp/last/tree {sha}
   cd /tmp/last/tree && git apply /home/user/supdb/handover/patches/pair010.patch && python3 /tmp/last/multi.py {MAIN}
   cp -r --update=none /home/user/supdb/bench/vendor/faster/. bench/vendor/faster/ ; cp -r --update=none /home/user/supdb/bench/vendor/v0-engine/. bench/vendor/v0-engine/ ; mkdir -p bench/vendor/v0 && cp -r --update=none /home/user/supdb/bench/vendor/v0/. bench/vendor/v0/
   cd bench && CARGO_TARGET_DIR=/home/user/supdb/bench/target cargo build --release --bin bench     (in the background, up to half an hour)
   cp /home/user/supdb/bench/target/release/bench /tmp/last/bench
4. rm -f /tmp/last/progress; setsid nohup bash /tmp/last/run.sh > /tmp/last/err 2>&1 &     Then look at /tmp/last/progress every ten minutes or so and do nothing else on the machine in between: no build, no test.
5. When FIRSTDONE stands in it: in a worktree of its own (git worktree add -B claude/final2-row-{nn} ../handin {sha}, once) make handover-last/ with out.tgz (tar czf handover-last/out.tgz -C /tmp/last out), progress, pair.err, err and model.txt (the model and the line of / in /proc/mounts); commit, git push origin claude/final2-row-{nn}, and tell session_01YFNoe1uFkw725kjpcxuR2F with send_message: "last {nn} {part} FIRSTDONE: commit ..., lines not exit 0: ...". The run goes on by itself meanwhile.
6. When ALLDONE stands in it: the same with handover-last-main/ (out-main in place of out), and "last {nn} {part} ALLDONE: commit ..., lines not exit 0: ...". An exit other than 0 is a result, not a fault: repeat nothing. Push to no other branch, never by force.

===== multi.py =====
{multi}===== end =====

===== run.sh =====
{run}===== end =====""")
