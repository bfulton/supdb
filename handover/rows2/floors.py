# floors.py OLD NEW: how the two machines' own floors differ, and every arm's rates by size
import json,statistics as st,sys,math,collections
B='/home/user/supdb/bench/runs/'
def load(f):
    d={}
    for m in json.load(open(B+f))['measurements']:
        v=[x for x in m['samples'] if x is not None]
        if v: d[m['arm'],m.get('size'),m['workload'],m['quantity']]=v
    return d
a,b=load(sys.argv[1]),load(sys.argv[2]); g=lambda v: math.exp(sum(map(math.log,v))/len(v))
for k in sorted(a,key=str):
    if k[0]=='floor' and k in b and st.median(a[k])>0: print('floor',k[1:], '%.3g -> %.3g'%(st.median(a[k]),st.median(b[k])))
T=collections.defaultdict(list)
for k in b:
    if k in a and 'per_s' in k[3] and not k[3].startswith('offered') and k[0]!='floor':
        x,y=st.median(a[k]),st.median(b[k])
        if x>0 and y>0: T[k[0],k[1]].append(y/x)
arms=sorted({k[0] for k in T}); sz=sorted({k[1] for k in T},key=lambda s:s or 0)
print('arm',sz)
for r in arms: print(f'{r:28}',' '.join('%.3f'%g(T[r,s]) if T.get((r,s)) else '-' for s in sz))
