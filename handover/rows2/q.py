# q.py OURS THEIRS REGEX: ratio (ours better > 1) by size in memory, "numbered/ids", from the rows at 6bee8d8; --abs prints medians
import json,statistics as st,sys,re,glob
B='/home/user/supdb/bench/runs/'
D={'n':{},'i':{}}
for f in glob.glob(B+('ooc' if '--ooc' in sys.argv else 'full')+'/*-6bee8d8.json'):
    r=json.load(open(f)); k='i' if r.get('keys')=='Ids' else 'n'; b=''
    if '--ooc' in sys.argv: b='%.4g'%((r['machine'].get('mem_limit_bytes') or 0)/2**30)
    for m in r['measurements']:
        v=[x for x in m['samples'] if x is not None]
        if v: D[k][m['arm'],(b+'@' if b else '')+str(m.get('size')),m['workload'],m['quantity']]=v
a,c,p=sys.argv[1:4]
rate=lambda q:('per_s' in q and not q.startswith(('offered','cpu')))
T={}
for k in D:
    for (arm,z,w,q),v in D[k].items():
        if arm!=a or not re.search(p,w+':'+q) or (c,z,w,q) not in D[k]: continue
        x,y=st.median(v),st.median(D[k][c,z,w,q])
        if x and y: T.setdefault(w+':'+q,{}).setdefault(z,{})[k]=(f'{x:.3g}v{y:.3g}' if '--abs' in sys.argv else f'{(x/y if rate(q) else y/x):.2f}')
zs=sorted({z for t in T.values() for z in t},key=lambda s:[float(u) for u in s.split('@')])
print(f'{a} / {c}:',' '.join(f'{int(z.split("@")[-1])//1000}K'+('@'+z.split('@')[0] if '@' in z else '') for z in zs))
for w in sorted(T): print(f'  {w:36}',' '.join('/'.join(T[w].get(z,{}).get(k,'-') for k in 'ni') for z in zs))
