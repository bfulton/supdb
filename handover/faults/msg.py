"""msg.py NN K/N|N,N,... SHA SHA2: the message that has machine NN run its part of the planted faults, or those numbers of them, over the engine of commit SHA, with the tools
of commit SHA2 (handover/faults). It only runs them and hands the output in."""
import sys
nn, part, SHA, SHA2 = sys.argv[1:5]
assert len(SHA) == 40 and len(SHA2) == 40 and ('/' in part or part.replace(',', '').isdigit())
PARENT = 'session_01YFNoe1uFkw725kjpcxuR2F'
print(f"""You are machine {nn} again, for a short job of another kind: some 310 small faults are planted in the engine of bfulton/supdb at one commit, each behind a switch, and for each the tests that are meant to fail are run. Your part is {part}. You only run it and hand its output in: no change to the code, no pull request, no analysis. Nothing else may run on this machine while it runs. About 40 minutes with the build. Start at once; ask nothing back unless something fails.

1. In /home/user/supdb (the tree clean): `git fetch origin claude/clever-euler-xj90tz` and `git switch --detach {SHA2}`.
2. If this container is a new one since your last job (no /tmp/look3 folder): `sh scripts/deps.sh` until it prints "all deps ready". `df -h /` must show 15 GB free or more; if not, remove target folders and old results of your own earlier jobs under /tmp, and nothing else.
3. `mkdir -p /tmp/faults && cp -r handover/faults /tmp/faults/tools`
4. Start it detached, in one shell command: `. /root/.cargo/env; export LIBCLANG_PATH=/usr/lib/llvm-18/lib; W=/tmp/faults setsid nohup bash /tmp/faults/tools/go.sh {SHA} {part} > /tmp/faults/log 2>&1 &`
   It makes a worktree, plants the faults there, builds the test programs (about ten minutes) and runs. It writes a line to /tmp/faults/progress at each step. Look at that file about every 10 minutes and no oftener, with a command that ends at once; use a scheduled wake-up or a background wait for its last line rather than a loop of looks.
5. When progress ends with ALLDONE, or if it stops early: on your branch claude/final2-row-{nn} (`git fetch origin claude/final2-row-{nn} && git switch -C claude/final2-row-{nn} origin/claude/final2-row-{nn}`), make the folder handover-faults/ with every file of /tmp/faults/out, progress and log; commit ("Planted faults, part {part}, machine {nn}"), push to that branch and no other (never by force). Then `git worktree remove --force /tmp/faults/tree`.
6. Tell the session {PARENT} with the send_message tool of claude-code-remote: "faults {nn} ALLDONE: commit <hash>" and the last line of /tmp/faults/out/run.txt. If it stopped early, the last 20 lines of /tmp/faults/log instead. Then end.""")
