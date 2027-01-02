"""forge.py TREE KIND=ROW.json...: writes into TREE (a scratch copy, never committed) a whole set of the release's rows made of
small ones, to try the writer of the pages on. KIND is memory-durable, memory-others, limit-1gib-durable ... each with or without
-ids, held-out, first-version. Every rung of a row is its small row's one rung, each sample moved by up to 3% so that no two are equal."""
import json,sys,os,random,copy,subprocess
tree=sys.argv[1]; src=dict(a.split('=',1) for a in sys.argv[2:])
top=subprocess.run(['git','-C',tree,'rev-parse','--show-toplevel'],capture_output=True,text=True,check=True).stdout.strip()
assert os.path.realpath(top)!='/home/user/supdb','TREE is the repository itself, or a folder of it: give a scratch copy'
K,M=1000,1000*1000
UP=[10*K,30*K,100*K,300*K,M]
GIB=1<<30
def kind(store,half,ids):
    k=('memory' if store.startswith('memory') else store.rsplit('-',1)[0])+'-'+half+('-ids' if ids else '')
    return k
stores={'memory-to-1m':(UP,0,M,7),'memory-3m':([3*M],3*M,3*M,7),'limit-1gib-3m':([3*M],3*M,3*M,3),'limit-1gib-10m':([10*M],10*M,10*M,3),
 'limit-1.25gib-3m':([3*M],3*M,3*M,3),'limit-1.25gib-10m':([10*M],10*M,10*M,3)}
n=0; made=[]
MOUNT='/dev/vda / ext4 rw,relatime,discard,no_prefetch_block_bitmaps,resv_strict,resuid=65534,resgid=65534'
fs=None
for k,p in src.items():
    m=json.load(open(p))['machine'].get('filesystem','')
    if 'nobarrier' not in m: fs=m; break
def forged(p,rungs,bottom,top,reps,seed,drop=()):
    rnd=random.Random(seed); r=json.load(open(p)); old=r['measurements']; out=[]
    for m in old:
        if m['arm'] in drop: continue
        if m.get('size') is None: out.append(m); continue
        for z in rungs:
            c=copy.deepcopy(m); c['size']=z; s=c['samples']; grow=(1+rnd.random()*0.3)
            want=max(reps,1)*max(len(s),1) if len(s)>1 else max(reps,1)
            c['samples']=[ (s[i%len(s)]*(grow if False else 1)*(1+(rnd.random()*.06 if c['quantity'].startswith('secs') else (rnd.random()-.5)*.06)) if isinstance(s[i%len(s)],float) and s[i%len(s)]!=int(s[i%len(s)]) else s[i%len(s)]) for i in range(want)]
            out.append(c)
    r['measurements']=out; r['asked']={**r['asked'],'bottom':bottom,'top':top,'reps':reps}
    r['fresh_process']=r.get('fresh_process')
    if 'nobarrier' in r['machine'].get('filesystem','') and fs: r['machine']['filesystem']=fs
    r['opened']=[o for o in r.get('opened',[]) if o[0] not in drop]
    lo=r.get('left_out') or []
    if drop: lo=lo+[[a,"no room at this size"] for a in drop]
    if lo: r['left_out']=lo
    return r
def put(r,where):
    global n
    n+=1; r['utc']='20270102T%02d%02d%02dZ'%(3+n//60,n%60,7)
    p=os.path.join(tree,'bench/runs',where,'%s-%s.json'%(r['utc'],r['sha'][:7])); os.makedirs(os.path.dirname(p),exist_ok=True)
    json.dump(r,open(p,'w'),ensure_ascii=False); made.append(p)
for store,(rungs,b,t,reps) in stores.items():
    for half in ('durable','others'):
        for ids in (False,True):
            k=kind(store,half,ids)
            if k not in src: print('NO SMALL ROW',k); continue
            drop=('faster-readcache',) if store=='limit-1gib-10m' else ()
            put(forged(src[k],rungs,b,t,reps,n,drop),'ooc' if 'limit' in store else 'full')
for k,w,rungs in (('held-out','quick',[10*K,30*K,100*K,300*K]),('first-version','first-version/quick',[10*K,30*K,100*K,300*K])):
    if k in src: put(forged(src[k],rungs,0,300*K,5,n),w)
    else: print('NO SMALL ROW',k)
print('made',len(made)); [print(p) for p in made]
