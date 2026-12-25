# reads of the pass before and after the publish, and the parts of the time to it
import subprocess,sys,os,statistics as st,tempfile,shutil
exe,size,n,extra=sys.argv[1],int(sys.argv[2]),int(sys.argv[3]),dict(a.split('=',1) for a in sys.argv[4:])
names="answer sync0 ordwb segwb segsync ordsync renamed open0 opened land0 landed dirdone".split()
rows=[]
for i in range(n):
    d=tempfile.mkdtemp(dir=os.environ['TMPDIR'])
    r=subprocess.run(['taskset','-c','3',exe,'run','--scale','quick','--top',str(size),'--bottom',str(size),'--arms','supdb','--passes','multi','--min-pass-ms','200','--reps','1','--fresh-process','--out',d],capture_output=True,text=True,env={**os.environ,'MARKS':'1',**extra})
    shutil.rmtree(d,ignore_errors=True)
    T=[l for l in r.stderr.splitlines() if l.startswith('ticks ')]
    M=[l for l in r.stderr.splitlines() if l.startswith('marks ')]
    if r.returncode or not T: print(r.stderr[-1500:]); sys.exit(2)
    t=[int(x) for x in T[0].split()[3:]]
    m=[int(x) for x in M[-1].split()[1:13]]; ans=m[0]; land=m[10]
    b=[x for x in t if x<=land]; a=[x for x in t if x>land]
    f=lambda v: (v[-1]-v[0])/(128*(len(v)-1)) if len(v)>2 else float('nan')
    tail=t[len(t)//2:]
    rows.append(dict(rate=128*(len(t)-1)/((t[-1]-t[0])/1e9),tab=f(b),seg=f(a),late=f(tail),ntab=128*max(0,len(b)-1),nall=128*(len(t)-1),passms=(t[-1]-t[0])/1e6,start=(t[0]-ans)/1e6,**{k:(v-ans)/1e6 for k,v in zip(names,m)}))
for k in rows[0]:
    v=[r[k] for r in rows]; v=[x for x in v if x==x]
    if v: print(f"{k:8} {st.median(v):12.2f}   {min(v):10.2f} {max(v):10.2f}")
