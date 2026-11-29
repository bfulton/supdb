"""Sum calls= counts and inclusive Ir from caller -> callee pairs in a callgrind file.
usage: calls.py OUT CALLEE_SUBSTR   prints caller, callee, calls, inclusive Ir"""
import sys, re, collections
out, pat = sys.argv[1], sys.argv[2]
fns = {}
def res(val):
    m = re.match(r'\((\d+)\)(?:\s+(.*))?$', val)
    if m:
        i = int(m.group(1))
        if m.group(2) is not None: fns[i] = m.group(2)
        return fns[i]
    return val
cur = None; cfn = None; pend = None
agg = collections.defaultdict(lambda: [0, 0])
for raw in open(out):
    line = raw.rstrip('\n')
    if pend is not None:
        toks = line.split()
        agg[pend][1] += int(toks[-1]) if len(toks) > 2 else 0
        pend = None; continue
    if line.startswith('fn='): cur = res(line[3:])
    elif line.startswith('cfn='): cfn = res(line[4:])
    elif line.startswith('calls='):
        n = int(line[6:].split()[0])
        if pat in cfn:
            agg[(cur, cfn)][0] += n; pend = (cur, cfn)
for (a, b), (n, ir) in sorted(agg.items(), key=lambda x: -x[1][0]):
    print(f'{n:>10,} calls {ir:>14,} incl  {a}  ->  {b}')
