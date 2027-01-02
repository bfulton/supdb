"""msg2.py NN MINUTES "CASES" "VARIANTS" [ENV]: what a fresh session is asked to do with its part of handover/look/look.sh, at the commit below,
which holds the two files. PARENT: the session that reads the answer."""
import sys
nn,mins,cases,variants=sys.argv[1:5]; env=sys.argv[5] if len(sys.argv)>5 else ''
assert len(sys.argv)<7 and (not env or '=' in env), 'the cases are one argument and the variants one: quote each'
SHA='d193a1438918cec1cf7285282f4c5ed8b9de4878'
PARENT='session_01YFNoe1uFkw725kjpcxuR2F'
n=sum(int(c.split('=')[1]) for c in cases.split())*len(variants.split())
print(f"""You are machine {nn} of eleven that run one timing experiment for the 0.2.0 release of bfulton/supdb. You only run it and hand its output in: no change to the code, no pull request, no analysis. Nothing else may run on this machine while it runs. About {mins} minutes after the build. Start at once; ask nothing back unless something fails.

1. In /home/user/supdb: `git fetch origin claude/determined-curie-j7q6l7` and `git switch --detach {SHA}` (the tree clean).
2. `sh scripts/deps.sh` until it prints "all deps ready" (some minutes; run it in the background and wait for that line). If it fails, answer with its last lines and stop.
3. As root: `mount -o remount,barrier=1 /`; then `grep ' / ' /proc/mounts` must show neither nobarrier nor barrier=0. If it still does, say so in your answer and go on.
4. `mkdir -p /tmp/look && cp handover/look/look.sh handover/look/look.patch /tmp/look/`
5. Start it detached, in one shell command: `. /root/.cargo/env; export LIBCLANG_PATH=/usr/lib/llvm-18/lib; {env+' ' if env else ''}setsid nohup bash /tmp/look/look.sh "{cases}" {variants} > /tmp/look/log 2>&1 &`
   It applies the patch, builds one program (10 to 20 minutes on a fresh machine), takes the patch back, then makes {n} runs of about 25 to 60 s each, and writes a line to /tmp/look/progress for each. Look at /tmp/look/build.log and /tmp/look/progress about every 10 minutes and no oftener, with a command that ends at once: any other work on the machine spoils the timings. Use a scheduled wake-up or a background wait for the last line rather than a loop of looks.
   Within its first two runs, check once that /tmp/look/out holds a .out file with lines that begin with "lag-burst" and "scan-lag", and that the run's line in progress says "exit 0". If not, answer with the end of the .err file, /tmp/look/log and /tmp/look/build.log, and stop.
6. When progress ends with ALLDONE: `git status --short` must show nothing changed under src or bench/src. Then, on your branch claude/final2-row-{nn} (`git fetch origin claude/final2-row-{nn} && git switch -C claude/final2-row-{nn} origin/claude/final2-row-{nn}`), make the folder handover-look/ with out.tgz (`tar czf handover-look/out.tgz -C /tmp/look out`), progress, log and the output of `lscpu`; commit ("Slow-scan experiment, machine {nn}"), push to that branch and no other (never by force).
7. Tell the session {PARENT} with the send_message tool of claude-code-remote: "look {nn} ALLDONE: commit <hash>, exit codes other than 0: <which>, CPU <model name>". If it stops early, send the last lines of /tmp/look/log, /tmp/look/build.log and /tmp/look/progress instead. Then end.""")
