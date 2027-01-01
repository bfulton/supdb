import math,sys,re
src=open('/tmp/pair010/cells.py').read()
exec(src.split("old, new, thr, pre = sys.argv[1], sys.argv[2], float(sys.argv[3]), sys.argv[4]")[1].split("s1, s2 =")[0])
names=['a-sync-10000','a-sync-100000','a-sync-1000000','a-sync-3000000','b-sync-ids-100000','b-sync-ids-3000000','d-bound-3000000','d-bound-ids-3000000','c-nosync-10000','c-nosync-100000','c-nosync-1000000','c-nosync-3000000','c-nosync-ids-100000','c-nosync-ids-3000000']
def pair(n):
    global old,new
    sfx='-nosync' if n.startswith('c-') else ''
    old,new='supdb-010'+sfx,'supdb-020'+sfx
    return read(n+'-1.out'),read(n+'-2.out')
def show(n,s,w,q):
    k=(w,q)
    if k not in s[0] or k not in s[1]: return None
    d=direction(w,q); g=[]
    for x in s:
        o,nw=x[k][0],x[k][1]
        if o<=0 or nw<=0: return None
        g.append((nw/o)**d)
    a=[x[k][0] for x in s]; b=[x[k][1] for x in s]
    return '%.2f/%.2f (0.1.0 %.4g,%.4g; 0.2.0 %.4g,%.4g)'%(g[0],g[1],a[0],a[1],b[0],b[1])
def block(title,names_,cells):
    print('### '+title)
    for n in names_:
        s=pair(n)
        for w,q in cells:
            r=show(n,s,w,q)
            if r: print(' ',n,w,q,r)
block('reads of absent keys',names,[('read-absent','reads_per_s_%dt'%t) for t in (1,2,3)])
block('mix F, nosync, 100000',['c-nosync-100000','c-nosync-ids-100000'],[('mix100-F','ops_per_s'),('mix100s-F','ops_per_s')])
block('scan after full rewrite, and the update burst',names,[('scan-lag','entries_per_s_upd100pct'),('lag-burst','secs_upd100pct')])
block('beside (point reads after the lag sweep)',names,[('beside-rewrite','reads_per_s'),('beside-rewrite','p50_us'),('beside-rewrite','p99_us'),('beside-rewrite','updates_per_s')])
block('commit p99 of both loads',names,[('load','commit_p99_us'),('load-shuffled','commit_p99_us')])
