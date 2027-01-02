# vsf.py NEW [OLD]: supdb-heldinplace over FASTER (rates; latencies inverted), and the buffered pairs that turned
import json,statistics as st,sys,math
B='/home/user/supdb/bench/runs/'
def load(f):
    d={}
    for m in json.load(open(B+f))['measurements']:
        v=[x for x in m['samples'] if x is not None]
        if v: d[m['arm'],m.get('size'),m['workload'],m['quantity']]=v
    return d
rate=lambda q:'per_s' in q and not q.startswith(('offered','cpu'))
lat=lambda q:('_us' in q or '_ms' in q) and 'cpu' not in q and 'per_io' not in q
n=load(sys.argv[1]); o=load(sys.argv[2]) if len(sys.argv)>2 else {}
def R(d,a,b,k):
    if (a,)+k in d and (b,)+k in d:
        x,y=st.median(d[(a,)+k]),st.median(d[(b,)+k])
        if x>0 and y>0: return x/y if rate(k[2]) else y/x
for a,b,oa in(('supdb-heldinplace','faster','supdb-heldnoframes'),('supdb-nosync','rocksdb-tuned-nosync','supdb-nosync'),('supdb-ingest','rocksdb-tuned-nosync','supdb-ingest'),('supdb-nosync','lmdb-nosync-writemap','supdb-nosync')):
    L=[]
    for k in sorted({k[1:] for k in n if k[0]==b},key=str):
        if rate(k[2]) or lat(k[2]):
            r=R(n,a,b,k)
            if r: L.append((r,R(o,oa,b,k),k))
    rr=[x for x,_,k in L if rate(k[2])]
    if not L: continue
    print(f'== {a} over {b}: {sum(x>=1 for x,_,_ in L)} of {len(L)} ahead, rates geomean {math.exp(sum(map(math.log,rr))/len(rr)):.2f}')
    for x,y,k in L:
        if b=='faster' or (y and y>=1 and x<1): print(f"   {x:.2f} (was {y:.2f})" if y else f"   {x:.2f}",k[0],k[1],k[2])
