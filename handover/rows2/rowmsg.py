"""rowmsg.py NN SHA 'MODEL' ROW [ROW...]: the message that gives machine NN its rows at SHA."""
import sys
nn,sha,model,rows=sys.argv[1],sys.argv[2],sys.argv[3],sys.argv[4:]
assert len(sha)==40 and rows
first,rest=rows[0],rows[1:]
print(f"""{nn}: the release's own rows, at commit {sha}. They take the place of every row before them. The rules are as before: one detached run, the same call again and again, exit 75 runs / 0 stands / 1 red, kept and not retaken / 2 refused.

1. If a row or a measurement of an older commit still runs on this machine, stop it: end only the processes of it you started (its parent first, then its bench children), check with ps that none is left, and leave its folders where they are. Cancel any check-in of your own for it.
2. As root: mount -o remount,barrier=1 /   Then `grep ' / ' /proc/mounts` must show no nobarrier and no barrier=0. Do this again after every restart of this machine, before the call: a row on a disk whose syncs flush nothing is refused, and one taken so does not stand.
3. In /home/user/supdb: git fetch origin claude/determined-curie-j7q6l7 && git switch --detach {sha}, tree clean (untracked target folders aside).
4. From bench: python3 -I scripts/final_rows.py --machine must say "{model}". If it says another, start nothing and tell me which.
5. 12 GB of disk free (bench/target/final holds your old rows' ledgers: tell me if it is the cause of too little, delete nothing).
6. From bench: python3 -I scripts/final_rows.py {first} --cpu '{model}'""" + (f""" . When it has given its verdict, the same call for {', then '.join(rest)}: one after the other, never together.""" if rest else "") + f"""

Run nothing else on the machine while a row runs, and build nothing but what the call builds. Look at it about every 10 minutes and do nothing else in between. After each row that stands, commit that one row file (bench/runs/...) on your own branch claude/final2-row-{nn} in a separate worktree, so the tree the run uses is not touched, push, and message me the file, the commit and the last lines of the call. If one is red or refused, message me at once and change nothing. No pull request.""")
