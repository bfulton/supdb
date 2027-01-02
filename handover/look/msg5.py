"""msg5.py NN SHA KIND: the message that has machine NN time a landing's walks of its pieces' bounds: over the segments in the order a merge
handed them, as before the cure (x), and in key order (s). KIND is look (bursts and the scans behind them) or beside (scans beside a
writer). SHA is the commit of claude/clever-euler-xj90tz that holds look5.patch; the engine is f991356f6's."""
import sys
nn, SHA, kind = sys.argv[1:4]; assert len(SHA) == 40 and kind in ('look', 'beside')
ENGINE = 'f991356f659731cc31347b0bcefc2b219f3913c9'; PARENT = 'session_01YFNoe1uFkw725kjpcxuR2F'
LOOK = kind == 'look'; W = '/tmp/look5' if LOOK else '/tmp/beside5'; n = 40 if LOOK else 60
run = f'bash {W}/tools/look.sh "i100=20" x s' if LOOK else f'bash {W}/tools/beside.sh {ENGINE} 6 rest:1:100:1000:150000:1024 norest:1:100:0:150000:1024 flat:1:100:0:0:1024 flatrest:1:100:1000:0:1024 nolimit:1:100:0:150000:0'
env = f'W={W}' + ('' if LOOK else ' PATCH=look5.patch VARIANTS="x s"')
what = 'a burst of rewrites and the scans behind it, one program run under two names by turns' if LOOK else 'scans beside a writer that writes every key of a store again, one program run under two names by turns'
print(f"""You are machine {nn} again, for a short timing job for the 0.2.0 release of bfulton/supdb: {what}. You only run it and hand its output in: no change to the code, no pull request, no analysis. Nothing else may run on this machine while it runs. About 30 minutes with the build. Start at once; ask nothing back unless something fails.

1. In /home/user/supdb (the tree clean; if it is not, `git stash -u` and say so at the end): `git fetch origin claude/clever-euler-xj90tz` and `git switch --detach {ENGINE}`.
2. If this container is a new one since your last job, `sh scripts/deps.sh` until it prints "all deps ready". As root `mount -o remount,barrier=1 /`; `grep ' / ' /proc/mounts` must then show neither nobarrier nor barrier=0. `df -h /` must show 12 GB free or more; if not, remove target folders and old results of your own earlier jobs under /tmp, and nothing else.
3. `rm -rf {W}; mkdir -p {W}/tools && git archive {SHA} handover/look | tar x -C {W}/tools --strip-components=2 && cp {W}/tools/look5.patch {W}/look.patch`
4. Start it detached, in one shell command: `. /root/.cargo/env; export LIBCLANG_PATH=/usr/lib/llvm-18/lib; {env} setsid nohup {run} > {W}/log 2>&1 &`
   It builds one program, then makes {n} runs and writes a line to {W}/progress for each. Look at that file about every 10 minutes and no oftener, with a command that ends at once: any other work on the machine spoils the timings. Use a scheduled wake-up or a background wait for its last line rather than a loop of looks. Within the first two runs, check once that the run's line says "exit 0"; if not, answer with {W}/log, the end of {W}/build.log and of the newest file in {W}/out, and stop.
5. When progress ends with ALLDONE: on your branch claude/final2-row-{nn} (`git fetch origin claude/final2-row-{nn} && git switch -C claude/final2-row-{nn} origin/claude/final2-row-{nn}`), make the folder handover-{kind}5/ with out.tgz (`tar czf handover-{kind}5/out.tgz -C {W} out`), progress, log and the output of `lscpu`; commit ("Bounds in key order, {kind}, machine {nn}"), push to that branch and no other (never by force).{'' if LOOK else f' Then `git worktree remove --force {W}/tree` and `rm -rf {W}/target`.'}
6. Tell the session {PARENT} with the send_message tool of claude-code-remote: "{kind}5 {nn} ALLDONE: commit <hash>, exit codes other than 0: <which>, CPU <model name>". If it stops early, send the last lines of {W}/log, build.log and progress instead. Then end.""")
