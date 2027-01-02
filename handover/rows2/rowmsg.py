"""rowmsg.py NN SHA 'MODEL' ROW [ROW...]: the message that gives machine NN its rows at SHA."""
import sys
nn,sha,model,rows=sys.argv[1],sys.argv[2],sys.argv[3],sys.argv[4:]
assert len(sha)==40 and rows
order=', then '.join(rows)
print(f"""{nn}: take {'this result row of the release' if len(rows)==1 else f'these {len(rows)} result rows of the release, one after the other and never two at once'}, at commit {sha}: {order}. It takes hours. No change to the code, no pull request, no analysis. Start at once; ask nothing back.

1. End whatever of an older job still runs here: only processes you started yourself. Check with ps that no bench, no test program and no compiler is left. Leave every folder where it is but your own trial stores under $TMPDIR and /dev/shm. Drop any check-in of yours for an older job.
2. As root: mount -o remount,barrier=1 /   Then `grep ' / ' /proc/mounts` must show neither nobarrier nor barrier=0. Do this again after EVERY restart of this machine, before anything else.
3. In /home/user/supdb: git fetch origin claude/clever-euler-xj90tz && git switch --detach {sha}   Then `git status --short --untracked-files=no` must print nothing.
4. In bench: python3 -I scripts/final_rows.py --machine   must print {model}. If it prints another, start nothing and tell me which.
5. df -h / must show 12 GB free or more. If not, say so and delete nothing but the target folders of worktrees you made yourself.
6. In bench: python3 -I scripts/final_rows.py {rows[0]} --cpu '{model}'
   The first call builds (some minutes: run it in the background) and starts the row on its own. THE SAME CALL AGAIN says how it stands: exit 75, it runs; 0, it stands, and the call names its file under bench/runs/; 1, it is red: kept, never taken again; 2, refused, and it says why. After a restart of the machine do step 2 and make the same call: it goes on from its last whole round.
   Make that call about every ten minutes and do nothing else on the machine in between: no build, no test, no second copy of anything.
7. When a row stands, bring its one file to your branch from a folder of its own, so that the tree the rows run in is not touched: git fetch origin claude/final2-row-{nn}; git worktree add -B claude/final2-row-{nn} ../rowbranch origin/claude/final2-row-{nn} (only the first time; where a worktree of that branch stands already, use it after git pull --ff-only); copy the file to the same path under ../rowbranch; there git add that file, git commit -m "Row NAME at {sha[:9]}", git push origin claude/final2-row-{nn}. Push to no other branch, never by force. Then tell session_01YFNoe1uFkw725kjpcxuR2F with send_message: "row {nn}: NAME stands, FILE, COMMIT" and the call's last lines.""" + ("" if len(rows)==1 else f"""
8. Then the same call with the next row's name, in the order above, until all {len(rows)} are in. Then say "rows {nn} ALLDONE".""") + """

If a row is red or refused, tell me at once with the call's words, and change nothing.""")
