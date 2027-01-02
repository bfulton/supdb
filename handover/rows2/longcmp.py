# longcmp.py NEW...: each long row's rate by arm (mean of the seconds after the first minute, and the slowest second) beside the 15b5e3a row of its workload and bound
import json,glob,statistics as st,sys
B='/home/user/supdb/bench/runs/long/'
load=lambda f: json.load(open(f))
def show(r):
    d={}
    for x in r['runs']:
        o=x['line']['ops']; t=o[60:] or o
        if not t: print('   no figures:',x['arm'],'killed' if x.get('killed') else 'NOT killed',round(x.get('killed_after') or 0)); continue
        d.setdefault((x['workload'],x['arm']),[]).append((st.mean(t),min(t),sorted(t)[len(t)//100]))
    return d
olds=[(f,load(f)) for f in sorted(glob.glob(B+'*15b5e3a*'))]
for n in sys.argv[1:]:
    r=load(B+n); w={x['workload'] for x in r['runs']}; lim=r['machine'].get('mem_limit_bytes')
    print(n,w,lim,r['machine']['cpu_model'],r['size'],r['secs'])
    for f,o in olds:
        if {x['workload'] for x in o['runs']}==w and bool(o['machine'].get('mem_limit_bytes'))==bool(lim):
            a,b=show(o),show(r); print(' old',f.split('/')[-1],o['machine']['cpu_model'])
            for k in b:
                p=lambda d,i:' '.join('%.3g'%t[i] for t in d.get(k,[])) or '-'
                print(f"   {k[1]:22} mean {p(a,0)} -> {p(b,0)}   slowest 1% second {p(a,2)} -> {p(b,2)}   slowest {p(a,1)} -> {p(b,1)}")
