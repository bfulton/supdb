#!/usr/bin/env python3
"""ratio.py REGEX ARM BASE=f1,f2 X=g1,g2: X over BASE in the better direction, a line a cell, a column a size (geometric mean over files of medians)."""
import json,sys,re,math,statistics as st
rx=re.compile(sys.argv[1]); arm=sys.argv[2]
up=lambda q:'per_s' in q
def load(ps):
    acc={}
    for p in ps.split(','):
        for m in json.load(open(p))['measurements']:
            if m['arm']==arm and m['samples'] and not re.match(r'(offered|secs|cpu|ops(?!_per_s)|commits)',m['quantity']):
                acc.setdefault((m['workload'],m['quantity']),{}).setdefault(m['size'],[]).append(st.median(m['samples']))
    return acc
a=load(sys.argv[3].split('=',1)[1]); b=load(sys.argv[4].split('=',1)[1])
zs=sorted({z for v in a.values() for z in v if z})
print(arm,zs)
gm=lambda v: math.exp(sum(map(math.log,v))/len(v)) if min(v)>0 else 0
for k in sorted(a):
    n=' '.join(k)
    if not rx.search(n) or k not in b: continue
    row=[]
    for z in zs:
        x,y=a[k].get(z),b[k].get(z)
        if not x or not y or gm(x)==0 or gm(y)==0: row.append('    -'); continue
        r=gm(y)/gm(x) if up(k[1]) else gm(x)/gm(y)
        row.append('%5.2f'%r)
    print('%-44s %s'%(n,' '.join(row)))
