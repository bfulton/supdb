#!/usr/bin/env python3
"""items.py SHORT [LIMITED]: every figure the roadmap's items quote from the rows, as (numbered / ids), ours better > 1.
Each is the median over the rounds of the rate over the other's (a latency's inverse), with the worst and best round after it."""
import json,glob,re,sys,statistics as st,math
B='/home/user/supdb/bench/runs/'
short=sys.argv[1]; lim=([a for a in sys.argv[2:] if not a.startswith('--')] or [short])[0]
D={}; SH={}
for p in sorted(glob.glob(B+'full/*-%s.json'%short)+glob.glob(B+'ooc/*-%s.json'%lim)):
    r=json.load(open(p)); k='i' if r.get('keys')=='Ids' else 'n'; b=r['machine'].get('mem_limit_bytes') or 0
    b={0:'mem',1<<30:'1',5<<28:'1.25'}[b]
    for m in r['measurements']:
        D[k,b,m.get('size'),m['arm'],m['workload'],m['quantity']]=m['samples']; SH[k,b,m.get('size'),m['arm']]=p.split('/')[-1]
rate=lambda q:('per_s' in q and not q.startswith(('offered','cpu')))
def rel(k,b,z,a,c,w,q):
    x=D.get((k,b,z,a,w,q)); y=D.get((k,b,z,c,w,q))
    if not x or not y: return None
    n=min(len(x),len(y)); rr=[(u/v if rate(q) else v/u) for u,v in zip(x[:n],y[:n]) if u and v]
    if not rr: return None
    mx=[u for u in x if u]; my=[v for v in y if v]
    m=st.median(mx)/st.median(my) if rate(q) else st.median(my)/st.median(mx)
    return m,min(rr),max(rr),len(rr)
def f(t): return '   -            ' if t is None else '%5.2f (%.2f-%.2f)'%t[:3]
def table(title,a,c,pat,b,sizes):
    print('\n## '+title+'  ['+a+' over '+c+', '+b+']')
    print(' '*34+''.join('%-36s'%('%dK'%(z//1000)) for z in sizes))
    ws=[]
    for (k,bb,z,arm,w,q) in D:
        if arm==a and bb==b and (w,q) not in ws and re.search(pat,w+':'+q): ws.append((w,q))
    for w,q in ws:
        line='  %-32s'%(w+':'+q).replace('ops_per_s','').replace('entries_per_s','scan')
        line+=''.join('%-36s'%(f(rel('n',b,z,a,c,w,q))+' /'+f(rel('i',b,z,a,c,w,q))) for z in sizes); print(line)
mem=[10000,30000,100000,300000,1000000,3000000]; big=[3000000,10000000]
if '--files' in sys.argv:
    for k in sorted(SH,key=str): print(k,SH[k])
for b in ('1','1.25'):
    table('A bound beside FASTER','supdb-heldpartinplace','faster',r'^(load|load-shuffled|load-put):(ops_per_s|commit_p99)|^(read|read-absent):reads_per_s|^mix[^:]*:ops_per_s$|^(scan-lag):updates_per_s|^(beside[^:]*):(reads_per_s|updates_per_s|p99_us|commit_p99_us)',b,big)
    for c in ('lmdb-nordahead','rocksdb-tuned','rocksdb-tuned-lz4'):
        table('The default beside '+c,'supdb',c,r'^(load|load-shuffled|load-put):(ops_per_s|commit_p99)|^(read|read-absent):reads_per_s|^(read-latency|multi-latency):p99|^scan:entries_per_s|^mix[^:]*:ops_per_s$|^scan-lag:(updates|entries)_per_s|^(beside[^:]*):(reads_per_s|updates_per_s|p99_us|p999_us|commit_p99_us|commit_p999_us)|^scan-mixed:entries',b,big)
    for c in ('supdb-nocache','supdb-nozpages','supdb-cache256tofit','supdb-noadvice'):
        table('The default beside '+c,'supdb',c,r'^(load|load-shuffled):(ops_per_s|commit_p99)|^read:reads_per_s|^scan:entries_per_s|^mix[^:]*:ops_per_s$|^scan-lag:(updates|entries)_per_s|^beside-rewrite:(reads_per_s|updates_per_s|commit_p99_us|commit_p999_us)',b,big)
for a,c in (('supdb','lmdb-nordahead'),('supdb','lmdb'),('supdb','rocksdb-tuned'),('supdb-nosync','rocksdb-tuned-nosync'),('supdb-nosync','lmdb-nosync-writemap'),('supdb-heldinplace','faster')):
    table('In memory',a,c,r'^(load|load-shuffled):(ops_per_s|commit_p99)|^scan-lag:(updates|entries)_per_s|^beside-rewrite:(reads_per_s|updates_per_s|commit_p99_us|commit_p999_us)|^(open|recover)','mem',mem)
