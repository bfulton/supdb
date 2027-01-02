"""labsum.py [raw REGEX]: what lab/main.rs printed on machine 04, once hand/folder.sh 04 handover-lab has brought it in."""
import os,re,statistics as st,collections,sys
D=os.environ.get('HAND', '/tmp/supdb-hand')+'/04/handover-lab/run.out'
sec='?'; runs=collections.defaultdict(lambda: collections.defaultdict(list)); cur=None
for l in open(D):
    l=l.rstrip('\n')
    if l.startswith('### mounted'): sec='nobarrier' if 'nobarrier' in l else 'barrier'; continue
    if l.startswith('## '): cur=(sec,' '.join(l.split()[2:])); continue
    if cur is None: continue
    m=re.match(r'(r\w+) ',l)
    if m: name=m.group(1); runs[cur][name].append([l])
    elif l.startswith('   ') and runs[cur]: runs[cur][name][-1].append(l)
if len(sys.argv)>1 and sys.argv[1]=='raw':
    for k in runs:
        if re.search(sys.argv[2],k[1]):
            for n in runs[k]: print(k,n); print('\n'.join(runs[k][n][0][:60]))
    sys.exit()
for k in runs:
    if not k[1].startswith('load'): continue
    print('==',k)
    for n,r in runs[k].items():
        f=lambda rx:[float(re.search(rx,x[0]).group(1)) for x in r]
        o=f(r': (\d+) ops/s'); c=f(r'cpu ([\d.]+)'); w=f(r'writer ([\d.]+)'); p=f(r'p99 (\d+)'); q=f(r'p999 (\d+)')
        print(f'{n:8} n {len(o):2} ops/s {st.median(o)/1e6:.3f}M ({min(o)/1e6:.2f}-{max(o)/1e6:.2f}) cpu {st.median(c):.3f} writer {st.median(w):.3f} p99 {st.median(p):.0f} p999 {st.median(q):.0f}')
