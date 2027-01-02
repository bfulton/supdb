"""sep.py: which counters separate the stores whose scans read pages back from those that do not, among slow rewrites; by the area under the curve.
It reads $HAND/storm/NN/out, as look/byshape.py does."""
import re, glob, os, sys, statistics as st
base=os.environ.get('HAND', '/tmp/supdb-hand')+'/storm/'
def q(f):
    r={}
    for l in open(f):
        p=l.split()
        if len(p)>=4 and p[0] in ('lag-burst','scan-lag'):
            try: r[p[0]+' '+p[1]]=(float(p[2]),float(p[3]))
            except ValueError: pass
    return r
def counters(f):
    seen={}; out=[{},{}]
    for l in open(f,errors='replace'):
        m=re.match(r'(lag\w+) \S+ (\d+) (.*)',l)
        if not m: continue
        k=(m[1],m[2]); i=seen.get(k,0); seen[k]=i+1
        if i>1: continue
        body=m[3]
        # "name value" pairs, with a prefix where several values follow one name
        for a,b in re.findall(r'([A-Za-z_][\w-]*) ([\d.]+)',body):
            out[i].setdefault(f'{m[1]}.{m[2]}.{a}',float(b))
        for a,b in re.findall(r'([A-Za-z_][\w-]*) (\d+(?:/\d+)+)',body):
            for j,x in enumerate(b.split('/')): out[i].setdefault(f'{m[1]}.{m[2]}.{a}/{j}',float(x))
    return out
rows=[]
for n in ('04','13','14'):
    for f in glob.glob(base+n+'/out/*.out'):
        v,i=re.match(r'([ab])-(\d+)',os.path.basename(f)).groups()
        t=q(f); c=counters(f[:-3]+'err')
        for arm in (0,1):
            g=lambda k:t[k][arm]
            rows.append(dict(c[arm],build=v,n=n,i=int(i),arm=arm,ref=g('scan-lag refaults_per_op_upd100pct'),bg=g('lag-burst bg_read_bytes_per_op_upd100pct'),secs=g('lag-burst secs_upd100pct'),scans=g('scan-lag entries_per_s_upd100pct')))
def auc(x,y):
    n=len(x)*len(y); 
    return sum((a>b)+.5*(a==b) for a in x for b in y)/n if n else float('nan')
which=sys.argv[1] if len(sys.argv)>1 else 'ab'
R=[r for r in rows if r['build'] in which and r['bg']>=100]
S1=[r for r in R if r['ref']>=3]; S0=[r for r in R if r['ref']<3]
print(which,'storms',len(S1),'slow without',len(S0))
keys=set(k for r in R for k in r if isinstance(r[k],float))-{'ref','bg','scans'}
L=[]
for k in keys:
    a=[r[k] for r in S1 if k in r]; b=[r[k] for r in S0 if k in r]
    if len(a)<5 or len(b)<5: continue
    L.append((abs(auc(a,b)-.5),k,st.median(a),st.median(b),auc(a,b)))
for d,k,a,b,u in sorted(L,reverse=True)[:45]: print(f'{k:48s} storm {a:12.4g}  not {b:12.4g}  auc {u:.2f}')
