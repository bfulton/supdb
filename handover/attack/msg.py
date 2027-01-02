"""msg.py NN KIND SECONDS SHA SEED [ONLY]: the message that has machine NN run the programs of handover/tests over the tree of commit SHA
(san.sh), built under KIND (plain, asan, tsan), each job for about SECONDS. It only runs them and hands the output in."""
import sys
nn, kind, secs, SHA, seed = sys.argv[1:6]; only = sys.argv[6] if len(sys.argv) > 6 else '.'
assert len(SHA) == 40 and kind in ('plain', 'asan', 'tsan') and "'" not in only
PARENT = 'session_01YFNoe1uFkw725kjpcxuR2F'
print(f"""You are machine {nn} again, for a job of another kind: programs that use a store of bfulton/supdb hard and from many threads, over one commit of the engine, built as {kind}. You only run them and hand their output in: no change to the code, no pull request, no analysis. Nothing else may run on this machine while they run. One to two hours with the build. Start at once; ask nothing back unless something fails.

1. In /home/user/supdb (the tree clean): `git fetch origin claude/clever-euler-xj90tz` and `git switch --detach {SHA}`. Nothing in that tree may change until the job ends.
2. If this container is a new one since your last job: `sh scripts/deps.sh` until it prints "all deps ready". `df -h /` must show 20 GB free or more; if not, remove target folders and old results of your own earlier jobs under /tmp, and nothing else.
3. Start it detached, in one shell command: `. /root/.cargo/env; export LIBCLANG_PATH=/usr/lib/llvm-18/lib; mkdir -p /tmp/attack; W=/tmp/attack SEED={seed} setsid nohup bash handover/attack/san.sh {kind} {secs} '{only}' > /tmp/attack/{kind}.out 2>&1 &`
   It builds (ten to forty minutes), then writes a line a job to /tmp/attack/{kind}/progress: its name, its exit, the tests that passed and failed, and how many reports a sanitizer made. Look at that file about every 15 minutes and no oftener, with a command that ends at once; use a scheduled wake-up or a background wait for its last line rather than a loop of looks.
   If a job's line shows an exit that is not 0, or reports that are not 0, tell the session {PARENT} at once (send_message tool of claude-code-remote): the line, and the first 40 lines of the failure from /tmp/attack/{kind}/log/NAME.log. Let the other jobs go on.
4. When progress ends with ALLDONE, or if it stops early: on your branch claude/final2-row-{nn} (`git fetch origin claude/final2-row-{nn} && git switch -C claude/final2-row-{nn} origin/claude/final2-row-{nn}`), make the folder handover-attack-{kind}/ with /tmp/attack/{kind}/progress, /tmp/attack/{kind}.out, and the log of every job that failed, each cut to its last 2 MB; commit ("Stress programs, {kind}, machine {nn}"), push to that branch and no other (never by force). Keep /tmp/attack as it is.
5. Tell the same session: "attack {nn} {kind} ALLDONE: commit <hash>", how many jobs ran and the lines of those that failed. If it stopped early, the last 20 lines of /tmp/attack/{kind}.out instead. Then end.""")
