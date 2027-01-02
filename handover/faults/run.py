#!/usr/bin/env python3
"""run.py TREE [-j N] [-t SECONDS] [-p K/N] FAULTS.py... [-- NUMBER...]
Each planted fault of TREE's built test programs turned on (ZZ_MUT=N) and the tests that are to fail run, one program a test.
A FAULTS.py holds F (the faults) and FAILS {number or (first, last): ["PROGRAM:TEST" or "UNIT TEST", ...]} and may hold ALSO, a list
of the same, tried in order until one fails, and SAME {number: why}, those that change nothing a program sees, which are not run; a test is named by its last part. -p K/N takes the Kth of N parts of the faults, from 1. First the control: every test named, with no fault on, has to pass.
Killed: a test ended in its own time with a failure, whose first panic is printed. HANG: none failed and one ran out of time.
"""
import sys, os, re, subprocess, glob, tempfile, shutil, time, threading, queue
S = os.path.realpath(os.environ.get('W', '/tmp/faults'))
a = sys.argv[1:]; tree = a.pop(0); jobs = 3; limit = 120; only = []; part = (1, 1)
if '--' in a:
    i = a.index('--'); only = [int(x) for x in a[i + 1:]]; a = a[:i]
files = []
while a:
    x = a.pop(0)
    if x == '-j': jobs = int(a.pop(0))
    elif x == '-t': limit = int(a.pop(0))
    elif x == '-p': part = tuple(map(int, a.pop(0).split('/')))
    else: files.append(x)
def program(name):
    c = [p for p in glob.glob(f'{tree}/target/checked/build/supdb/*/out/{name}-*') if '.' not in os.path.basename(p) and os.access(p, os.X_OK)]
    return max(c, key=os.path.getmtime) if c else None
progs, lists = {}, {}
def named(t):
    prog, test = t.split(':', 1) if re.match(r'^[a-z_]+:[^:]', t) else ('supdb', t)
    if prog not in progs:
        progs[prog] = program(prog)
        o = subprocess.run([progs[prog], '--list'], capture_output=True, text=True, cwd=tree).stdout if progs[prog] else ''
        lists[prog] = [l[:-6] for l in o.splitlines() if l.endswith(': test')]
    c = [l for l in lists[prog] if l == test or l.endswith('::' + test)]
    if len(c) != 1: print(f'NO TEST {t}: {len(c)} of the name', flush=True)
    return (prog, c[0] if c else test)
def run(prog, test, n):
    if not progs[prog]: return 'none', f'no program {prog}', 0
    d = tempfile.mkdtemp(prefix='mut-', dir=S); env = dict(os.environ, TMPDIR=d, RUST_BACKTRACE='0')
    env.pop('ZZ_MUT', None)
    if n: env['ZZ_MUT'] = str(n)
    t = time.time(); out = d + '.log'
    with open(out, 'wb') as f:
        p = subprocess.Popen([progs[prog], '--exact', test, '--nocapture'], stdout=f, stderr=subprocess.STDOUT, env=env, cwd=tree, start_new_session=True)
        try: r = p.wait(limit)
        except subprocess.TimeoutExpired:
            r = None
            try: os.killpg(p.pid, 9)
            except ProcessLookupError: pass
            p.wait()
    text = open(out, errors='replace').read(); os.unlink(out); shutil.rmtree(d, ignore_errors=True)
    took = time.time() - t
    if r is None: return 'hang', '', took
    if r == 0: return ('pass' if ' 1 passed' in text else 'none'), '', took
    lines = [l for l in text.splitlines() if l.strip()]
    at = next((i for i, l in enumerate(lines) if 'panicked at' in l), None)
    said = ' '.join(lines[at:at + 2]) if at is not None else (lines[-1] if lines else f'exit {r}')
    said = said.replace(S + '/', '')
    return 'FAIL', f'[{r}] ' + said[:260], took
plan, same, planted = {}, {}, set()
for f in files:
    g = {}; exec(open(f).read(), g); same.update(g.get('SAME', {}))
    nums = [e[0] for e in g['F'] if isinstance(e[0], int)]
    nums += [int(n) for e in g['F'] for n in re.findall(r'(?:ZZ|zz)\((\d+)\)', e[-1])]
    planted.update(nums)
    fails = {}
    for k, v in g.get('FAILS', {}).items():
        for n in (range(k[0], k[1] + 1) if isinstance(k, tuple) else [k]): fails.setdefault(n, []).extend(v)
    for n in sorted(set(nums) | set(fails)):
        plan[n] = list(dict.fromkeys(plan.get(n, []) + [named(x) for x in fails.get(n, []) + g.get('ALSO', [])]))
if only: plan = {n: plan.get(n, []) for n in only}
plan = {n: plan[n] for n in sorted(plan) if n in planted and n not in same}  # a range of FAILS may hold numbers of none
plan = {n: plan[n] for n in sorted(plan)[part[0] - 1::part[1]]}
if part[0] == 1:
    for n in sorted(same): print(f'{n} same: {same[n]}', flush=True)
tests = sorted({t for v in plan.values() for t in v})
def many(work):
    q = queue.Queue(); [q.put(w) for w in work]; res = {}; lock = threading.Lock()
    def go():
        while True:
            try: w = q.get_nowait()
            except queue.Empty: return
            r = w[1]()
            with lock: res[w[0]] = r; w[2](w[0], r)
    th = [threading.Thread(target=go) for _ in range(jobs)]; [t.start() for t in th]; [t.join() for t in th]
    return res
bad = []
def said(t, r):
    if r[0] != 'pass': bad.append(t); print(f'CONTROL {t[0]} {t[1]}: {r[0]} {r[1]}', flush=True)
many([(t, (lambda t=t: run(t[0], t[1], 0)), said) for t in tests])
print(f'control: {len(tests)} tests, {len(bad)} not passed', flush=True)
def one(n):
    hang = None
    for t in plan[n]:
        if t in bad: continue
        r = run(t[0], t[1], n)
        if r[0] == 'FAIL': return 'killed', f'{t[0]} {t[1]} {r[2]:.0f}s {r[1]}'
        if r[0] == 'hang': hang = hang or f'{t[0]} {t[1]}'
    return ('HANG', hang) if hang else ('LIVES', f'{len(plan[n])} tests')
res = many([(n, (lambda n=n: one(n)), lambda n, r: print(f'{n} {r[0]} {r[1]}', flush=True)) for n in sorted(plan)])
c = {}
for r in res.values(): c[r[0]] = c.get(r[0], 0) + 1
print('end:', ', '.join(f'{v} {k}' for k, v in sorted(c.items())), '| live or hung:', sorted(n for n, r in res.items() if r[0] != 'killed'))
