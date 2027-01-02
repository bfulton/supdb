#!/usr/bin/env python3
"""med.py REGEX [-a ARM] LABEL=f1,f2,... LABEL=...: per label the geometric mean over files of medians, and the ratio to the first label."""
import json,sys,re,math,statistics as st
args=sys.argv[1:]; rx=re.compile(args.pop(0)); arm=None
if args[0]=='-a': args.pop(0); arm=args.pop(0)
def load(paths):
    acc={}
    for p in paths.split(','):
        d=json.load(open(p))
        for m in d['measurements']:
            if arm and m['arm']!=arm: continue
            acc.setdefault((m['workload'],m['quantity'],m.get('size')),[]).append(st.median(m['samples']))
    return acc
def gm(v):
    return math.exp(sum(math.log(x) for x in v)/len(v)) if all(x>0 for x in v) else sum(v)/len(v)
L=[a.split('=',1) for a in args]; data=[(n,load(p)) for n,p in L]
print('%-44s %9s '%('','size')+' '.join('%18s'%n for n,_ in data))
base=data[0][1]
for k in sorted(base,key=lambda k:(k[0],k[1],k[2] or 0)):
    n='%s %s'%(k[0],k[1])
    if not rx.search(n): continue
    b=gm(base[k]); row=[]
    for _,d in data:
        if k not in d: row.append('%18s'%'-'); continue
        v=gm(d[k]); spread=max(d[k])/min(d[k]) if min(d[k])>0 else 0
        row.append('%10.4g (%5.2f)'%(v,v/b if b else 0))
    print('%-44s %9s '%(n,k[2])+' '.join(row))
