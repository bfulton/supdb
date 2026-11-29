"""The cells of a pair-shared.sh sitting pair: each binary's median a
sitting, head over base, and how many of the alternated runs head won;
with a second argument, every rep."""
import json,glob,statistics as st,sys,collections
d=collections.defaultdict(list)   # (sitting,bin,cell) -> samples
runs=collections.defaultdict(list) # (sitting,bin,cell) -> per-run median
for f in sorted(glob.glob(sys.argv[1]+'/*/passes/quick/*.json')):
    tag=f[len(sys.argv[1]):].strip('/').split('/')[0]; s,i,b=tag.split('-')
    for m in json.load(open(f))['measurements']:
        if m['arm']=='floor': continue
        c=m['workload']+' '+m['quantity'].replace('ops_per_s_','')
        d[(s,b,c)]+=m['samples']; runs[(s,b,c)].append(st.median(m['samples']))
cells=sorted({k[2] for k in d})
print("%-26s %8s %8s %6s   %8s %8s %6s   %s"%("cell (Mops/s)","base1","head1","h/b","base2","head2","h/b","wins head (runs, both)"))
for c in cells:
    row=[c]; w=0;n=0
    for s in '12':
        bm=st.median(d[(s,'base',c)])/1e6; hm=st.median(d[(s,'head',c)])/1e6
        row+=[bm,hm,hm/bm]
        for x,y in zip(runs[(s,'base',c)],runs[(s,'head',c)]): n+=1; w+= y>x
    print("%-26s %8.3f %8.3f %6.3f   %8.3f %8.3f %6.3f   %d/%d"%(*row,w,n))
if len(sys.argv)>2:
    for c in cells:
        for s in '12':
            for b in ('base','head'):
                print(c,s,b,' '.join('%.2f'%(x/1e6) for x in d[(s,b,c)]))
