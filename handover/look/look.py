"""look.py DIR... [-v]: each case and variant of look.sh: how many of its stores kept the scans' copies through the full rewrite, how many had
slow scans after it, and the times; with -v a line a store."""
import sys,re,glob,os,statistics as st,collections
args=[a for a in sys.argv[1:] if not a.startswith('-')]; verbose='-v' in sys.argv
rows=[]
def num(p,s,d=float('nan')):
    m=re.search(p,s); return float(m[1]) if m else d
for d in args:
    for f in sorted(glob.glob(d+'/*.out')):
        m=re.match(r'([in]\d{3})-([a-z]+)-(\d+)\.out',os.path.basename(f))
        if not m: continue
        q={}
        for l in open(f):
            p=l.split()
            if len(p)>=4 and p[0] in ('lag-burst','scan-lag'):
                try: q[p[0]+' '+p[1]]=(float(p[2]),float(p[3]))
                except ValueError: pass
        if 'lag-burst secs_upd100pct' not in q: print('no cells in',f); continue
        seen={}; C=[{},{}]; looks=[[],[]]; at=0
        for l in open(f[:-3]+'err',errors='replace'):
            m2=re.match(r'(lag\w+) \S+ (\d+) (.*)',l)
            if m2:
                k=(m2[1],m2[2]); j=seen.get(k,0); seen[k]=j+1
                if j<2: C[j][k]=m2[3]
        # A pair's first rep runs the second arm first, and the counters stand in the order run.
        for arm in (0,1):
            c=C[1-arm]; lc=c.get(('lagcounters','100'),''); de=c.get(('lagcountersdelta','100'),''); dv=c.get(('lagdev','100'),'')
            g=lambda n:num(r'\b%s=(-?\d+)'%n,de,0.0)
            r=dict(d=d,case=m[1],v=m[2],i=int(m[3]),arm=arm,
              s100=q['lag-burst secs_upd100pct'][arm],s10=q['lag-burst secs_upd10pct'][arm],s1=q['lag-burst secs_upd1pct'][arm],
              sc=q['scan-lag secs_upd100pct'][arm],sc10=q['scan-lag secs_upd10pct'][arm],sc1=q['scan-lag secs_upd1pct'][arm],
              w100=q['scan-lag weighted_ms_upd100pct'][arm],w10=q['scan-lag weighted_ms_upd10pct'][arm],w1=q['scan-lag weighted_ms_upd1pct'][arm],wall=q['scan-lag weighted_ms_updall'][arm],
              rate=q['scan-lag entries_per_s_upd100pct'][arm],ref=q.get('scan-lag refaults_per_op_upd100pct',(0.0,0.0))[arm],
              th=num(r'thread ([\d.]+)ms',lc),anon=num(r'anon_mb (\d+)',c.get(('lagburst','100'),'')),grants=g('cache_copies_grants'),revokes=g('cache_copies_revokes'),unsc=g('upkeep_abandons_unscanned'),ab=g('upkeep_abandons'),merges=g('merges_landed'))
            rows.append(r)
cases=sorted({r['case'] for r in rows}); vs=sorted({r['v'] for r in rows},key=lambda v:(v!='x',len(v),v))
for c in cases:
    print('==',c)
    for v in vs:
        s=[r for r in rows if r['case']==c and r['v']==v]
        if not s: continue
        md=lambda k:st.median(r[k] for r in s); mn=lambda k:sum(r[k] for r in s)/len(s)
        slow=[r for r in s if r['ref']>=3]; kept=[r for r in s if r['th']>=1000]
        print('%-4s %3d stores | kept %3d, slow scans %3d (of them kept %d) | rewrite med %.2f mean %.2f, scans after med %.3f mean %.3f, both med %.2f mean %.2f | 10%%: %.3f + %.3f, 1%%: %.4f + %.3f | rate med %.3g M/s | weighted 100%% med %.0f mean %.0f, 10%% %.0f, 1%% %.1f, all med %.0f mean %.0f | grants %.2f revokes %.2f unscanned %.2f'%(v,len(s),len(kept),len(slow),sum(r['th']>=1000 for r in slow),md('s100'),mn('s100'),md('sc'),mn('sc'),st.median(r['s100']+r['sc'] for r in s),sum(r['s100']+r['sc'] for r in s)/len(s),md('s10'),md('sc10'),md('s1'),md('sc1'),md('rate')/1e6,md('w100'),mn('w100'),md('w10'),md('w1'),md('wall'),mn('wall'),mn('grants'),mn('revokes'),mn('unsc')))
        if verbose:
            for r in s: print('     %s-%s-%d.%d s100 %.2f scans %.3f ref %.1f thread %.0f anon %.0f grants %.0f revokes %.0f unsc %.0f merges %.0f'%(r['case'],r['v'],r['i'],r['arm'],r['s100'],r['sc'],r['ref'],r['th'],r['anon'],r['grants'],r['revokes'],r['unsc'],r['merges']))
