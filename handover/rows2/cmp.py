import json,statistics as st,sys,math,collections
B='/home/user/supdb/bench/runs/'
def load(f):
    r=json.load(open(B+f)); d={}
    for m in r['measurements']:
        v=[x for x in m['samples'] if x is not None]
        if v: d[m['arm'],m.get('size'),m['workload'],m['quantity']]=v
    return d
def rate(q): return 'per_s' in q and not q.startswith(('offered','cpu'))
def lat(q): return ('_us' in q or '_ms' in q or q.startswith(('open_','ms'))) and 'cpu' not in q
old,new=load(sys.argv[1]),load(sys.argv[2]); own=sys.argv[3:] or ['supdb','supdb-nozpages','supdb-nocache','supdb-noadvice']
ctl=['faster','lmdb','lmdb-nordahead','rocksdb-tuned','rocksdb-tuned-lz4','rocksdb-plain','faster-readcache']
ratio={}
for k in new:
    if k in old and (rate(k[3]) or lat(k[3])):
        a,b=st.median(old[k]),st.median(new[k])
        if a>0 and b>0: ratio[k]=(b/a if rate(k[3]) else a/b, a,b)
g=lambda v: math.exp(sum(map(math.log,v))/len(v)) if v else float('nan')
for name,arms in (('own',own),('controls',ctl)):
    for a in arms:
        v=[x[0] for k,x in ratio.items() if k[0]==a and rate(k[3])]; w=[x[0] for k,x in ratio.items() if k[0]==a and lat(k[3])]
        if v: print(f'{name:9}{a:22} rates {g(v):.3f} of {len(v)}, latencies {g(w):.3f} of {len(w)}')
by=collections.defaultdict(list)
for k,x in ratio.items():
    if k[0] in ctl: by[k[1:]].append(x[0])
print('cells of supdb under 0.85 of the old, beside what the controls did there:')
for k,x in sorted(ratio.items(),key=lambda t:t[1][0]):
    if k[0]=='supdb' and x[0]<.85:
        c=by.get(k[1:],[]); print(f"  {x[0]:.2f}  {k[2]}:{k[3]} {k[1]}  {x[1]:.4g} -> {x[2]:.4g}  controls {' '.join('%.2f'%y for y in sorted(c))}  new {' '.join('%.3g'%y for y in new[k])} old {' '.join('%.3g'%y for y in old[k])}")
