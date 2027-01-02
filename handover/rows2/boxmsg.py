#!/usr/bin/env python3
"""boxmsg.py NN OLD NEW CASE...: the message that has idle machine NN run container.sh over two commits (full SHAs)."""
import hashlib, os, sys
nn, old, new, *cases = sys.argv[1:]
assert len(old) == 40 and len(new) == 40 and cases
f = open(os.path.dirname(os.path.abspath(__file__)) + '/../after/container.sh').read()
h = hashlib.sha256(f.encode()).hexdigest()
print(f"""{nn}: a store beside scans in small memory groups, two commits by turns. About an hour and a half. Nothing else beside it. Start at once, no questions back unless something fails. Nothing of it is a row.

1. At least 6 GB of disk free, and no bench process of yours running (if not, say so and stop).
2. Write the file below as /tmp/boxes/container.sh byte for byte (it ends with a newline after its last line); sha256 {h}
3. cd /home/user/supdb && git status --short     must print nothing; then git fetch origin claude/determined-curie-j7q6l7 && git switch --detach {new} && sh scripts/deps.sh     (ends with "all deps ready")
4. cd /tmp/boxes && setsid nohup bash container.sh {old} {new} {' '.join(cases)} > /tmp/boxes/log 2>&1 &
   It builds one example of the suite at each commit first (about ten minutes), then runs. Look at /tmp/boxes/log every 20 minutes or so; it must end with ALLDONE. A run that is killed is a result, not a fault: repeat nothing. "not built" or "no group" is a fault: stop and tell me.
5. On your branch claude/final2-row-{nn} make the folder handover-boxes/ with /tmp/boxes/out/ and /tmp/boxes/log in it, commit, push, and answer "boxes {nn} ALLDONE: commit ...". No pull request, no reading of the figures needed.

===== container.sh =====
{f}===== end =====""")
