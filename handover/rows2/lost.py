#!/usr/bin/env python3
"""lost.py SHORT LIMITED: every rate and latency Supdb is behind in by more than 5% at the median, grouped by competitor and pass, with the sizes and how far"""
import json,glob,sys,statistics as st,re
B='/home/user/supdb/bench/runs/'; short,lim=sys.argv[1],sys.argv[2]
rate=lambda q:('per_s' in q and not q.startswith(('offered','cpu')))
lat=lambda q:('_us' in q or '_ms' in q) and 'cpu' not in q and 'per_io' not in q and 'per_op' not in q
P={'mem':[('supdb','lmdb'),('supdb','rocksdb-tuned'),('supdb-nosync','lmdb-nosync-writemap'),('supdb-nosync','rocksdb-tuned-nosync'),('supdb-heldinplace','faster')],
   'ooc':[('supdb','lmdb-nordahead'),('supdb','rocksdb-tuned'),('supdb','rocksdb-tuned-lz4'),('supdb-heldpartinplace','faster')]}
T={}
for p in sorted(glob.glob(B+'full/*-%s.json'%short)+glob.glob(B+'ooc/*-%s.json'%lim)):
    r=json.load(open(p)); b=r['machine'].get('mem_limit_bytes') or 0; k='i' if r.get('keys')=='Ids' else 'n'
    d={(m['arm'],m.get('size'),m['workload'],m['quantity']):[x for x in m['samples'] if x] for m in r['measurements']}
    for a,c in P['ooc' if b else 'mem']:
        for (arm,z,w,q),v in d.items():
            if arm!=a or not v or not (rate(q) or lat(q)): continue
            o=d.get((c,z,w,q))
            if not o: continue
            x,y=st.median(v),st.median(o); e=x/y if rate(q) else y/x
            T.setdefault(('limit ' if b else 'memory ')+a+' v '+c,{}).setdefault(w+':'+q,[]).append((b>>20,z,k,e))
for g in T:
    print('\n#',g)
    for wq in sorted(T[g]):
        L=T[g][wq]; lost=[x for x in L if x[3]<.95]
        if lost: print('  %-34s %2d of %2d lost, worst %.2f: '%(wq,len(lost),len(L),min(x[3] for x in lost))+' '.join('%s%s%s:%.2f'%(('%d/'%x[0]) if x[0] else '','%dK'%(x[1]//1000) if x[1] else '-',x[2],x[3]) for x in sorted(lost)))
