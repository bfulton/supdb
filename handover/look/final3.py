"""final3.py DIR...: for each case and variant of part three: stores, kept, slow, and the means of the burst, the scans after it, their sum and the weighted lag."""
import sys,re,glob,os,statistics as st
rows=[]
for d in sys.argv[1:]:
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
        de=[]
        for l in open(f[:-3]+'err',errors='replace'):
            if re.match(r'lagcountersdelta \S+ 100 ',l): de.append(dict(x.split('=') for x in l.split()[3:] if '=' in x))
        for arm in (0,1):
            c=de[1-arm] if len(de)>=2 else {}
            g=lambda k:float(c.get(k,0))
            rows.append(dict(case=m[1],v=m[2],gave=g('upkeep_abandons_unscanned')>0 or g('upkeep_abandons')>0,uns=g('upkeep_abandons_unscanned')>0,
              b=q['lag-burst secs_upd100pct'][arm],s=q['scan-lag secs_upd100pct'][arm],w=q['scan-lag weighted_ms_upd100pct'][arm],
              ref=q.get('scan-lag refaults_per_op_upd100pct',(0.,0.))[arm],b10=q['lag-burst secs_upd10pct'][arm],s10=q['scan-lag secs_upd10pct'][arm],
              b1=q['lag-burst secs_upd1pct'][arm],s1=q['scan-lag secs_upd1pct'][arm],wall=q['scan-lag weighted_ms_updall'][arm]))
me=lambda s,k:sum(r[k] for r in s)/len(s); md=lambda s,k:st.median(r[k] for r in s)
for c in sorted({r['case'] for r in rows}):
    for v in sorted({r['v'] for r in rows if r['case']==c},key=lambda v:v!='o'):
        s=[r for r in rows if r['case']==c and r['v']==v]; kept=[r for r in s if not r['uns']]
        print('%s %s | %3d stores, kept %3d, slow %3d | rewrite mean %.2f med %.2f | scans mean %.3f med %.3f | sum mean %.2f med %.2f | weighted mean %.0f med %.0f | 10%%: %.3f+%.3f 1%%: %.4f+%.3f | all weighted mean %.0f med %.0f'%(c,v,len(s),len(kept),sum(r['ref']>=3 for r in s),me(s,'b'),md(s,'b'),me(s,'s'),md(s,'s'),sum(r['b']+r['s'] for r in s)/len(s),st.median(r['b']+r['s'] for r in s),me(s,'w'),md(s,'w'),me(s,'b10'),me(s,'s10'),me(s,'b1'),me(s,'s1'),me(s,'wall'),md(s,'wall')))
