#!/usr/bin/env python3
"""msg010.py NN SHA PART: the message that has machine NN compare 0.1.0 with the commit SHA, one part of three, each pass alone in
its process: `synced`, `unsynced`, or `bounded` (3M keys under 1 and 1.25 GiB in a limited row's shape)."""
import hashlib, os, sys
nn, sha, part = sys.argv[1:4]
S = os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + '/'
multi = open(S + 'bis/multi.py').read()
patch = open(S + 'patches/pair010.patch').read()
P = "load read read-absent read-threaded scan mixes mixes-scrambled ycsb lag beside"
go = {
 'synced': f'''for p in {P}; do
  for s in 10000 100000 1000000 3000000; do go sync-$p supdb-010 supdb-020 $s --reps 6 --passes $p; done
  for s in 100000 3000000; do go syncids-$p supdb-010 supdb-020 $s --reps 6 --passes $p --keys ids; done
done''',
 'unsynced': f'''for p in {P}; do
  for s in 10000 100000 1000000 3000000; do go nosync-$p supdb-010-nosync supdb-020-nosync $s --reps 6 --passes $p; done
  for s in 100000 3000000; do go nosyncids-$p supdb-010-nosync supdb-020-nosync $s --reps 6 --passes $p --keys ids; done
done''',
 'bounded': '''L=load,read,read-absent,scan,mixes,ycsb,lag,beside
go b100 supdb-010 supdb-020 3000000 --bound 1073741824 --reps 6 --passes $L --ops-div 10
go b100ids supdb-010 supdb-020 3000000 --bound 1073741824 --reps 6 --passes $L --ops-div 10 --keys ids
go b125 supdb-010 supdb-020 3000000 --bound 1342177280 --reps 6 --passes $L --ops-div 10
go b125ids supdb-010 supdb-020 3000000 --bound 1342177280 --reps 6 --passes $L --ops-div 10 --keys ids''',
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
print(f"""{nn}: the release's engine beside 0.1.0, the part "{part}", about two hours or three. Nothing else beside it. Start at once, no questions back unless something fails. Nothing of it is a row.

1. As root: mount -o remount,barrier=1 /   Then `grep ' / ' /proc/mounts` must show no nobarrier and no barrier=0. At least 6 GB of disk free. Note the processor's model name.
2. Write the two files below byte for byte (each ends with a newline after its last line) and check their sha256:
   /tmp/last/multi.py  {h(multi)}
   /tmp/last/run.sh    {h(run)}
3. Then, and stop and tell me if a step fails:
   cd /home/user/supdb && git fetch origin claude/determined-curie-j7q6l7 tag v0.1.0 && git switch --detach {sha}
   sh scripts/deps.sh     (ends with "all deps ready")
   git worktree add --detach /tmp/last/tree {sha}
   git show e6c499ec6d0b02aff836f7c924e883dd089ebf91:handover/patches/pair010.patch > /tmp/last/pair010.patch     (sha256 {h(patch)})
   cd /tmp/last/tree && git apply /tmp/last/pair010.patch && python3 /tmp/last/multi.py
   cp -rn /home/user/supdb/bench/vendor/faster/. bench/vendor/faster/ ; cp -rn /home/user/supdb/bench/vendor/v0-engine/. bench/vendor/v0-engine/ ; mkdir -p bench/vendor/v0 && cp -rn /home/user/supdb/bench/vendor/v0/. bench/vendor/v0/
   cd bench && CARGO_TARGET_DIR=/home/user/supdb/bench/target cargo build --release --bin bench     (in the background, up to half an hour)
   cp /home/user/supdb/bench/target/release/bench /tmp/last/bench
4. setsid nohup bash /tmp/last/run.sh > /tmp/last/err 2>&1 &     Look at /tmp/last/progress every 20 minutes or so.
5. When it ends with ALLDONE: on your branch claude/final2-row-{nn} make handover-last/ with out.tgz (tar czf handover-last/out.tgz -C /tmp/last out), progress, pair.err, err and model.txt (the model and the line of / in /proc/mounts), commit, push, and answer "last {nn} {part} ALLDONE: commit ..., lines not exit 0: ...". An exit other than 0 is a result, not a fault: repeat nothing.

===== multi.py =====
{multi}===== end =====

===== run.sh =====
{run}===== end =====""")
