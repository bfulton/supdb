"""msg.py NN MINUTES "CASES" "VARIANTS" [ENV]: the message that gives machine NN its part of look.sh. FIRST=1: the one that is given the
files and puts them on its branch for the others, who fetch them there (FROM=17)."""
import os,sys,hashlib
S=os.path.dirname(os.path.abspath(__file__))+'/'
nn,mins,cases,variants=sys.argv[1:5]; env=sys.argv[5] if len(sys.argv)>5 else ''
assert len(sys.argv)<7 and (not env or '=' in env), 'the cases are one argument and the variants one: quote each'
SHA='5356d7e75b497ca945c64d12b1d0907e62cf3bac'
sh=open(S+'look.sh').read(); pa=open(S+'look.patch').read()
h=lambda t: hashlib.sha256(t.encode()).hexdigest()
assert sh.endswith('\n') and pa.endswith('\n') and '=====' not in sh and '===== ' not in pa
n=sum(int(c.split('=')[1]) for c in cases.split())*len(variants.split())
first=os.environ.get('FIRST'); frm=os.environ.get('FROM','17')
if first:
    files=f"""2. mkdir -p /tmp/look, and write these two files byte for byte (each ends with a newline after its last line); check their sha256 before going on, since the patch's lines begin with spaces that matter:
/tmp/look/look.sh     {h(sh)}
/tmp/look/look.patch  {h(pa)}
   Then, before anything else, put both files as they are in handover-look-in/ on your branch claude/final2-row-{nn}, commit and push: other machines are waiting to fetch them from there. Then back to the commit of step 1.

===== look.sh =====
{sh}===== end =====

===== look.patch =====
{pa}===== end =====
"""
else:
    files=f"""2. mkdir -p /tmp/look, and get two files that machine {frm} puts on its branch within a few minutes: every 30 s or so, for 15 minutes at most, `git fetch origin claude/final2-row-{frm}` and, once `git show origin/claude/final2-row-{frm}:handover-look-in/look.patch` answers, `git show` both handover-look-in/look.sh and handover-look-in/look.patch of that branch into /tmp/look/. Their sha256 must be
/tmp/look/look.sh     {h(sh)}
/tmp/look/look.patch  {h(pa)}
   If not, or if they never come, say so and stop.
"""
print(f"""{nn}: a job of about {mins} minutes, and before it what an empty machine installs and builds. Nothing of it is a row. Nothing else beside it. Start at once, no questions back unless something fails.

1. In /home/user/supdb: git fetch origin claude/determined-curie-j7q6l7 && git switch --detach {SHA} (tree clean, untracked target folders aside).
   As root: mount -o remount,barrier=1 / ; then `grep ' / ' /proc/mounts` must show neither nobarrier nor barrier=0.
{files}
3. sh scripts/deps.sh, which ends with "all deps ready". Then start it detached: {env+' ' if env else ''}setsid nohup bash /tmp/look/look.sh "{cases}" {variants} > /tmp/look/log 2>&1 &
   It applies the patch, builds one binary (4 to 6 minutes, longer on a machine that has built nothing yet), takes the patch back, then makes {n} runs of about 25 to 60 s each. After the build, look at /tmp/look/progress every 10 minutes or so.
4. When progress ends with ALLDONE: `git -C /home/user/supdb status --short` must show nothing changed under src or bench/src. Make handover-look/ on your branch claude/final2-row-{nn} with out.tgz (tar czf handover-look/out.tgz -C /tmp/look out), progress and log, commit, push, and answer "look {nn} ALLDONE: commit ..., exit codes other than 0: ...". If it stops early, answer with the last lines of /tmp/look/log, /tmp/look/build.log and /tmp/look/progress.""")
