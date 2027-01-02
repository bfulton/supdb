# turned.py OLD NEW: cells of supdb against each comparator that changed side, with both rows' medians
import json,statistics as st,sys
B='/home/user/supdb/bench/runs/'
def load(f):
    r=json.load(open(B+f)); d={}
    for m in r['measurements']:
        v=[x for x in m['samples'] if x is not None]
        if v: d[m['arm'],m.get('size'),m['workload'],m['quantity']]=v
    return d
rate=lambda q:'per_s' in q and not q.startswith(('offered','cpu'))
lat=lambda q:('_us' in q or '_ms' in q) and 'cpu' not in q and 'per_io' not in q
old,new=load(sys.argv[1]),load(sys.argv[2])
base={'lmdb':'supdb','lmdb-nordahead':'supdb','rocksdb-tuned':'supdb','lmdb-nosync':'supdb-buffered','rocksdb-tuned-nosync':'supdb-buffered'}
hi,lo=1.0,1.0
W=dict.fromkeys(('won','lost','turned to ours','turned against'),0)
for (a,n,w,q),v in sorted(new.items(),key=str):
    if a not in base or not(rate(q) or lat(q)): continue
    k=(base[a],n,w,q)
    if k not in new: continue
    f=lambda d:(st.median(d[k])/st.median(d[a,n,w,q])) if k in d and (a,n,w,q) in d and st.median(d[a,n,w,q])>0 and st.median(d[k])>0 else None
    x,y=f(old),f(new)
    if y is None: continue
    if lat(q): x,y=(1/x if x else None),1/y
    W['won' if y>=1 else 'lost']+=1
    if x is None: continue
    if x>=1 and y<1:
        W['turned against']+=1
        if x/y>1.1: print(f'  against {a:15}{n} {w}:{q}  {x:.2f} -> {y:.2f}   ours {" ".join("%.3g"%t for t in new[k])} theirs {" ".join("%.3g"%t for t in new[a,n,w,q])}')
    if x<1 and y>=1: W['turned to ours']+=1
print(sys.argv[2],W)
