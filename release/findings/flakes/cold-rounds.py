import sys,glob,re,statistics as st
d=sys.argv[1]
rows=[]
for f in glob.glob(d+'/*/stderr'):
    for l in open(f):
        if l.startswith('coldround '):
            p=l.split()
            rows.append(dict(run=f,arm=p[1],att=int(p[2]),kind=p[3],i=int(p[4]),wall=float(p[6]),cpu=float(p[8]),vol=int(p[10]),invol=int(p[12]),c0=int(p[14]),c1=int(p[15])))
def q(v,p): v=sorted(v); return v[min(len(v)-1,int(p*len(v)))]
for kind in ('ctl','cold'):
    r=[x for x in rows if x['kind']==kind]
    w=[x['wall'] for x in r]; c=[x['cpu'] for x in r]
    print(kind,'rounds',len(r),'wall us p10/50/90/99: %.0f %.0f %.0f %.0f'%tuple(q(w,p)/1e3 for p in (.1,.5,.9,.99)),'| cpu us: %.0f %.0f %.0f %.0f'%tuple(q(c,p)/1e3 for p in (.1,.5,.9,.99)),
      '| invol>0: %d'%sum(x['invol']>0 for x in r),'vol>0: %d'%sum(x['vol']>0 for x in r),'moved in round: %d'%sum(x['c0']!=x['c1'] for x in r),'wall>1.5cpu: %d'%sum(x['wall']>1.5*x['cpu'] for x in r))
# pairs
from collections import defaultdict
g=defaultdict(dict)
for x in rows: g[(x['run'],x['arm'],x['att'],x['i'])][x['kind']]=x
tot=0; lose_w=0; lose_c=0; lose_w_dist=0
cls=defaultdict(lambda:[0,0])
for k,v in g.items():
    if len(v)<2: continue
    tot+=1
    a,b=v['ctl'],v['cold']
    lw = b['wall']<=a['wall']; lc=b['cpu']<=a['cpu']
    lose_w+=lw; lose_c+=lc
    tag=('ctl-invol' if a['invol'] else '')+(' ctl-moved' if a['c0']!=a['c1'] else '')+(' ctl-wait' if a['wall']>1.5*a['cpu'] else '')+(' cores-differ' if a['c0']!=b['c0'] else '')
    cls[tag or 'ctl clean, same core'][0]+=1; cls[tag or 'ctl clean, same core'][1]+=lw
print('pairs',tot,'control not faster by wall',lose_w,'by cpu',lose_c)
for t,(n,l) in sorted(cls.items(), key=lambda kv:-kv[1][0]): print('  %-45s pairs %5d  control not faster (wall) %4d  %.2f'%(t,n,l,l/n))
