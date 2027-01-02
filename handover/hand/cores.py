#!/usr/bin/env python3
"""cores.py ROW...: processors an arm keeps busy, rate x cpu_us_per_op, by workload and size (median of reps)."""
import json,sys,statistics as st
for f in sys.argv[1:]:
    d=json.load(open(f)); A={}
    for m in d['measurements']:
        A[(m['arm'],m['workload'],m['quantity'],m.get('size'))]=m['samples']
    print('==',f)
    arms=sorted({k[0] for k in A}); sizes=sorted({k[3] for k in A if k[3]})
    for w in ('load','load-shuffled','mix100s-A','mix100s-B','mix100s-D','mix100s-E','mix100s-F','mix100-A','mix100-F'):
        for a in arms:
            row=[]
            for z in sizes:
                r=A.get((a,w,'ops_per_s',z)); c=A.get((a,w,'cpu_us_per_op',z))
                row.append('%5.2f'%(st.median([x*y/1e6 for x,y in zip(r,c)])) if r and c else '    -')
            if any('-' not in x for x in row): print('%-14s %-32s %s'%(w,a,' '.join(row)))
