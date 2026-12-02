#!/usr/bin/env python3
# cgself.py A [B]: self instructions by function from a callgrind dump; with
# B, the functions of both side by side, by the size of their difference.
import re, sys, subprocess
def demangle(names):
    try:
        out = subprocess.run(['rustfilt'], input='\n'.join(names), capture_output=True, text=True).stdout.split('\n')
        if len(out) >= len(names): return out[:len(names)]
    except Exception: pass
    return names
def load(path):
    # A dump after the first names a function by the number an earlier
    # dump of the run gave it: the parts before this one are read for names.
    names = {}; cost = {}; cur = None; skip = False
    m = re.match(r'(.*)\.(\d+)$', path)
    if m:
        for k in range(1, int(m.group(2))):
            try:
                for line in open('%s.%d' % (m.group(1), k), errors='replace'):
                    mm = re.match(r'c?fn=\((\d+)\) (.*)$', line)
                    if mm: names[mm.group(1)] = mm.group(2).strip()
            except OSError: pass
    for line in open(path, errors='replace'):
        mm = re.match(r'cfn=\((\d+)\) (.*)$', line)
        if mm: names[mm.group(1)] = mm.group(2).strip()
        m = re.match(r'fn=\((\d+)\)(?: (.*))?$', line)
        if m:
            if m.group(2): names[m.group(1)] = m.group(2).strip()
            cur = names.get(m.group(1), m.group(1)); continue
        m = re.match(r'c?f[il]=|cfn=|cob=|ob=|fe=', line)
        if m: continue
        if line.startswith('calls='): skip = True; continue
        m = re.match(r'[+\-]?\d+ (\d+)', line) or re.match(r'\* (\d+)', line)
        if m and cur is not None:
            if skip: skip = False; continue
            cost[cur] = cost.get(cur, 0) + int(m.group(1))
    return cost
def short(n): return re.sub(r'\[[0-9a-f]+\]|::h[0-9a-f]{16}', '', n)
a = load(sys.argv[1])
if len(sys.argv) == 2:
    for n, c in sorted(a.items(), key=lambda kv: -kv[1])[:40]: print('%12d  %s' % (c, short(n)[:150]))
    print('%12d  total' % sum(a.values()))
else:
    b = load(sys.argv[2])
    A = {}; B = {}
    for n, c in a.items(): A[short(n)] = A.get(short(n), 0) + c
    for n, c in b.items(): B[short(n)] = B.get(short(n), 0) + c
    rows = sorted(((B.get(n, 0) - A.get(n, 0), A.get(n, 0), B.get(n, 0), n) for n in set(A) | set(B)), key=lambda r: -abs(r[0]))
    print('%12s %12s %12s' % ('B-A', 'A', 'B'))
    for d, x, y, n in rows[:45]: print('%+12d %12d %12d  %s' % (d, x, y, n[:140]))
    print('%+12d %12d %12d  total' % (sum(B.values()) - sum(A.values()), sum(A.values()), sum(B.values())))
