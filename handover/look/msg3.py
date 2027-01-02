"""msg4.py NN MINUTES "CASES" "VARIANTS" [ENV]: the third part of the slow-scan experiment, over the cured tree: handover/look/look3.patch, in a
folder of its own. The file $SHA3 holds the engine's commit and the commit of this branch that holds the patch."""
import os, sys
nn,mins,cases,variants=sys.argv[1:5]; env=sys.argv[5] if len(sys.argv)>5 else ''
assert len(sys.argv)<7 and (not env or '=' in env), 'the cases are one argument and the variants one: quote each'
SHA,SHA2=open(os.environ['SHA3']).read().split()
PARENT='session_01YFNoe1uFkw725kjpcxuR2F'
n=sum(int(c.split('=')[1]) for c in cases.split())*len(variants.split())
print(f"""You are machine {nn} again: the third part of the slow-scan timing experiment for the 0.2.0 release of bfulton/supdb, over a new engine commit with a cure in it, each run against the same program with the cure switched off. You only run it and hand its output in: no change to the code, no pull request, no analysis. Nothing else may run on this machine while it runs. About {mins} minutes after the build. Start at once; ask nothing back unless something fails.

1. In /home/user/supdb (the tree clean): `git fetch origin claude/clever-euler-xj90tz` and `git switch --detach {SHA}`.
2. If this container is a new one since your last job (no /tmp/look folder): `sh scripts/deps.sh` until it prints "all deps ready", and as root `mount -o remount,barrier=1 /`. In any case `grep ' / ' /proc/mounts` must show neither nobarrier nor barrier=0; if it still does after the remount, say so in your answer and go on. `df -h /` must show 15 GB free or more; if not, remove target folders and old results of your own earlier jobs under /tmp, and nothing else.
3. `mkdir -p /tmp/look3 && git show {SHA2}:handover/look/look3.patch > /tmp/look3/look.patch && git show {SHA2}:handover/look/look.sh > /tmp/look3/look.sh`
4. Start it detached, in one shell command: `. /root/.cargo/env; export LIBCLANG_PATH=/usr/lib/llvm-18/lib; export W=/tmp/look3; {env+' ' if env else ''}setsid nohup bash /tmp/look3/look.sh "{cases}" {variants} > /tmp/look3/log 2>&1 &`
   It applies the patch, builds one program, takes the patch back, then makes {n} runs and writes a line to /tmp/look3/progress for each. Look at /tmp/look3/build.log and /tmp/look3/progress about every 10 minutes and no oftener, with a command that ends at once: any other work on the machine spoils the timings. Use a scheduled wake-up or a background wait for the last line rather than a loop of looks.
   Within its first two runs, check once that /tmp/look3/out holds a .out file with lines that begin with "lag-burst" and "scan-lag", and that the run's line in progress says "exit 0". If not, answer with the end of the .err file, /tmp/look3/log and /tmp/look3/build.log, and stop.
5. When progress ends with ALLDONE: `git status --short` must show nothing changed under src or bench/src. Then, on your branch claude/final2-row-{nn} (`git fetch origin claude/final2-row-{nn} && git switch -C claude/final2-row-{nn} origin/claude/final2-row-{nn}`), make the folder handover-look3/ with out.tgz (`tar czf handover-look3/out.tgz -C /tmp/look3 out`), progress, log and the output of `lscpu`; commit ("Slow-scan experiment, third part, machine {nn}"), push to that branch and no other (never by force).
6. Tell the session {PARENT} with the send_message tool of claude-code-remote: "look3 {nn} ALLDONE: commit <hash>, exit codes other than 0: <which>, CPU <model name>". If it stops early, send the last lines of /tmp/look3/log, /tmp/look3/build.log and /tmp/look3/progress instead. Then end.""")
