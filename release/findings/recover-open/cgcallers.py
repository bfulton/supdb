#!/usr/bin/env python3
# cgcallers.py DUMP PATTERN: who calls the functions whose name holds
# PATTERN in a callgrind dump, by the calls' inclusive instructions.
import re, sys
path, pat = sys.argv[1], sys.argv[2]
names = {}
m = re.match(r'(.*)\.(\d+)$', path)
if m:
    for k in range(1, int(m.group(2))):
        try:
            for line in open('%s.%d' % (m.group(1), k), errors='replace'):
                mm = re.match(r'c?fn=\((\d+)\) (.*)$', line)
                if mm: names[mm.group(1)] = mm.group(2).strip()
        except OSError: pass
cur = None; callee = None; want = False; out = {}
for line in open(path, errors='replace'):
    mm = re.match(r'cfn=\((\d+)\)(?: (.*))?$', line)
    if mm:
        if mm.group(2): names[mm.group(1)] = mm.group(2).strip()
        callee = names.get(mm.group(1), mm.group(1)); continue
    mm = re.match(r'fn=\((\d+)\)(?: (.*))?$', line)
    if mm:
        if mm.group(2): names[mm.group(1)] = mm.group(2).strip()
        cur = names.get(mm.group(1), mm.group(1)); continue
    mm = re.match(r'calls=(\d+)', line)
    if mm: want = True; ncalls = int(mm.group(1)); continue
    if want:
        want = False
        mm = re.match(r'[+\-]?\d+ (\d+)', line) or re.match(r'\* (\d+)', line)
        if mm and callee and pat in callee:
            k = (cur, callee); c = out.get(k, (0, 0)); out[k] = (c[0] + int(mm.group(1)), c[1] + ncalls)
for (cur, callee), (c, n) in sorted(out.items(), key=lambda kv: -kv[1][0])[:14]:
    print('%12d %9d calls  %s' % (c, n, re.sub(r'\[[0-9a-f]+\]', '', cur)[:130]))
