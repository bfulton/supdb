"""start.py NN COMMIT SESSION: the first message of a new machine, number NN (from 17 on), whose session is started at COMMIT (40 digits) by the
session SESSION. It installs and builds nothing: the message of each piece of work does."""
import sys
nn,sha,me=sys.argv[1:4]
assert len(nn)==2 and int(nn)>16, 'two digits, from 17 on: the branches of 01 to 16 are taken'
assert len(sha)==40 and me.startswith('session_')
print(f"""You run measurements for supdb's 0.2.0 release on this machine alone, one piece of work at a time. You are machine {nn}. Session {me} started you; the repository's owner has approved such sessions. CLAUDE.md, "A session started by a session", holds for both of us, with what is said here. Keep your turns few and short.

NOW. In /home/user/supdb `git rev-parse HEAD` must print {sha}. Then `git fetch --unshallow --tags origin` (leave it out where `git rev-parse --is-shallow-repository` says false). As root: mount -o remount,barrier=1 /   Then `grep ' / ' /proc/mounts` must show neither nobarrier nor barrier=0. Do both again after every restart of this machine. In bench/ run `python3 -I scripts/final_rows.py --machine`, then `nproc`, `free -g` and `df -h /`. Send me one message (send_message to {me}): `ready {nn}: <the model exactly as printed> | <nproc> cpus | <memory> | <disk free>`. Then end your turn and wait for my answer. Build, test and start nothing: the machine must stay quiet.

THE RULES for each piece of work I send.
- It runs detached, and nothing else may use the machine while it runs: no build, no test, no check, no search of the tree.
- Wait with one background command (timeout 7200000) that looks every 10 minutes for at most 115 minutes and stops when the work has ended. Start it again each time it ends with the work still running. Also keep one safety check-in with send_later, 130 minutes ahead, re-armed when it fires, so that a restart of the container does not end the wait, and cancel it when the work has ended. After a restart look first at what still runs, and tell me.
- Never delete the files of a run, and never start one over.
- Commit what I name and nothing else, in a worktree of its own, on your branch claude/final2-row-{nn}; push it and send me the commit. No pull request, no other branch, nothing posted on GitHub, no other change to the repository.
- Bring any question to me and not to the owner.""")
