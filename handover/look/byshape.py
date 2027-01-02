"""byshape.py: storm.sh's stores by whether the scans' copies were kept and whether the scans after were slow. It reads $HAND/storm/NN/out, what
hand/folder.sh NN handover-storm brings in of machines 04, 13 and 14, unpacked there by hand."""
import re,glob,os,statistics as st
base=os.environ.get('HAND', '/tmp/supdb-hand')+'/storm/'
rows=[]
for n in ('04','13','14'):
    for f in glob.glob(base+n+'/out/*.out'):
        v,i=re.match(r'([ab])-(\d+)',os.path.basename(f)).groups(); q={}
        for l in open(f):
            p=l.split()
            if len(p)>=4 and p[0] in ('lag-burst','scan-lag') and p[1].endswith('upd100pct'):
                try: q[p[0]+' '+p[1][:-10]]=(float(p[2]),float(p[3]))
                except ValueError: pass
        seen={}; C=[{},{}]
        for l in open(f[:-3]+'err',errors='replace'):
            m=re.match(r'(lag\w+) supdb (\d+) (.*)',l)
            if not m: continue
            k=(m[1],m[2]); j=seen.get(k,0); seen[k]=j+1
            if j<2: C[j][k]=m[3]
        for arm in (0,1):
            lc=C[arm][('lagcounters','100')]
            rows.append(dict(v=v,n=n,s=q['lag-burst secs'][arm],e=q['scan-lag entries_per_s'][arm],ref=q['scan-lag refaults_per_op'][arm],w=q['scan-lag weighted_ms'][arm],sc=q['scan-lag secs'][arm],kept=float(re.search(r'thread ([\d.]+)ms',lc)[1])>=1000))
for v in 'ab':
    for kept in (0,1):
        for storm in (0,1):
            s=[r for r in rows if r['v']==v and r['kept']==bool(kept) and (r['ref']>=3)==bool(storm)]
            if s: print(v,'kept' if kept else 'given up','slow scans' if storm else 'not','%3d'%len(s),'rewrite med %.2f s | scans after %.2f M/s med, %.3f s | weighted med %.0f mean %.0f'%(st.median(r['s'] for r in s),st.median(r['e'] for r in s)/1e6,st.median(r['sc'] for r in s),st.median(r['w'] for r in s),sum(r['w'] for r in s)/len(s)))
    s=[r for r in rows if r['v']==v]; print(v,'all: weighted med %.0f mean %.0f; burst + its pass mean %.2f s'%(st.median(r['w'] for r in s),sum(r['w'] for r in s)/len(s),sum(r['s']+r['sc'] for r in s)/len(s)))
