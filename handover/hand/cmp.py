#!/usr/bin/env python3
"""cmp.py REGEX BASE[:ARM] OTHER[:ARM]...: each other's median over the base's, by workload, quantity and size."""
import json,sys,re,statistics as st
def load(spec):
    path,_,arm=spec.partition(':')
    d=json.load(open(path)); out={}
    for m in d['measurements']:
        if arm and m['arm']!=arm: continue
        out[(m['workload'],m['quantity'],m.get('size'))]=st.median(m['samples'])
    return out
rx=re.compile(sys.argv[1]); files=[load(f) for f in sys.argv[2:]]
for k in sorted(files[0],key=lambda k:(k[0],k[1],k[2] or 0)):
    n='%s %s'%(k[0],k[1])
    if not rx.search(n): continue
    b=files[0][k]
    print('%-46s %9s %12.4g '%(n,k[2],b),' '.join(('%12.4g(%5.2f)'%(f[k],f[k]/b) if b else '%12.4g'%f[k]) if k in f else '-' for f in files[1:]))
