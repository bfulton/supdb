# vsfs.py ROW: supdb-heldinplace over FASTER, a line a cell, by size
import json,statistics as st,sys,math,collections
d={}
for m in json.load(open('/home/user/supdb/bench/runs/'+sys.argv[1]))['measurements']:
    v=[x for x in m['samples'] if x is not None]
    if v: d[m['arm'],m.get('size'),m['workload'],m['quantity']]=st.median(v)
rate=lambda q:'per_s' in q and not q.startswith(('offered','cpu'))
lat=lambda q:('_us' in q or '_ms' in q) and 'cpu' not in q and 'per_io' not in q
T=collections.defaultdict(dict)
for (a,n,w,q),x in d.items():
    if a=='faster' and (rate(q) or lat(q)) and ('supdb-heldinplace',n,w,q) in d:
        y=d['supdb-heldinplace',n,w,q]
        if x>0 and y>0: T[w,q][n]=y/x if rate(q) else x/y
sz=sorted({n for t in T.values() for n in t}); print('cell',sz)
g=collections.defaultdict(list)
for k in sorted(T):
    print(f"{k[0]}:{k[1]:28}",' '.join(f"{T[k][n]:.2f}" if n in T[k] else '-' for n in sz))
    if rate(k[1]):
        for n in T[k]: g[n].append(T[k][n])
print('geomean of rates',' '.join('%.2f'%math.exp(sum(map(math.log,g[n]))/len(g[n])) for n in sz))
