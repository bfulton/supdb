#!/usr/bin/env python3
"""name.py SHORT [LIMITED] [--part]: name the rows of commit SHORT, and the rows under a memory limit
of commit LIMITED where it is given, in the pages and in the suite's tests. The rows are the split ones
of scripts/final_rows.py: each store in a row of the synced arms and a row of the others. --part names
what is there and says what is missing. Run in the repository's root."""
import json,re,glob,sys
short=sys.argv[1][:7]; lshort=([a for a in sys.argv[2:] if not a.startswith('--')] or [short])[0][:7]; part='--part' in sys.argv; B='bench/runs/'
have={}
for p in sorted(glob.glob(B+'full/*-%s.json'%short)+glob.glob(B+'ooc/*-%s.json'%lshort)):
    r=json.load(open(p)); ids=r.get('keys')=='Ids'; lim=r['machine'].get('mem_limit_bytes'); a=r['asked']
    arms={m['arm'] for m in r['measurements']}
    store='to-1m' if a['top']==1_000_000 else '3m' if not lim else '%s-%dm'%({1<<30:'1gib',5<<28:'1.25gib'}[lim],a['top']//1_000_000)
    assert ('faster' in arms)!=('supdb' in arms),(p,'neither half')
    k=(ids,store,'others' if 'faster' in arms else 'durable')
    assert k not in have,(k,p,have[k]); have[k]=p
order=[(s,h) for s in ('to-1m','3m','1gib-3m','1gib-10m','1.25gib-3m','1.25gib-10m') for h in ('durable','others')]
missing=[(i,)+o for i in (False,True) for o in order if (i,)+o not in have]
if missing: print('missing',missing)
assert part or not missing
rows=[have[(False,)+o] for o in order if (False,)+o in have]; ids=[have[(True,)+o] for o in order if (True,)+o in have]
fv=sorted(glob.glob(B+'first-version/quick/*-%s.json'%short)); ho=[p for p in sorted(glob.glob(B+'quick/*-%s.json'%short)) if any(m['workload']=='heldout' for m in json.load(open(p))['measurements'])]
if not part: assert len(fv)==1 and len(ho)==1,(fv,ho)
s=open('README.md').read()
for tag,v in (('rows',rows),('ids',ids),('numbered',rows),('first-version',fv),('held-out',ho)):
    if not v: continue
    line='<!-- %s: %s -->'%(tag,' '.join(v))
    s,n=re.subn(r'<!-- %s: .*? -->'%tag,lambda m:line,s)
    if n==0 and tag=='held-out':
        a=re.search(r'<!-- numbered: .*? -->',s); s=s[:a.end()]+'\n\n'+line+s[a.end():]; n=1
    assert n==1,(tag,n)
def slot(s,what,before):
    o='<!-- printed: %s -->'%what
    if o in s: return s
    b='<!-- printed: %s -->'%before; assert s.count(b)==1,b
    return s.replace(b,o+'\n\n<!-- /printed -->\n\n'+b)
open('README.md','w').write(slot(s,"what the keys' shape changes",'the table of cells'))
k=(False,'3m','durable')
if k in have:
    s=open('docs/design.md').read(); s,n=re.subn(r'<!-- rows: .*? -->','<!-- rows: %s -->'%have[k],s); assert n==1; open('docs/design.md','w').write(s)
# The tests' rows.
p='bench/src/readme.rs'; s=open(p).read(); cut=lambda x:x[len('bench/'):]
def lst(v): return ''.join('        "%s",\n'%cut(x) for x in v)
s,n=re.subn(r'const ROWS: \[&str; \d+\] = \[\n.*?\n    \];',lambda m:'const ROWS: [&str; %d] = [\n%s    ];'%(len(rows),lst(rows)),s,flags=re.S); assert n==1
if fv: s,n=re.subn(r'const FIRST_NOW: &str = "[^"]*";','const FIRST_NOW: &str = "%s";'%cut(fv[0]),s); assert n==1
def cat(v): return ' \\\n         '.join(cut(x) for x in v)
for name,v in (('IDS',ids),('NUMBERED',rows)):
    s,n=re.subn(r'const %s: &str = "[^"]*";'%name,lambda m:'const %s: &str = "%s";'%(name,cat(v)),s); assert n==1,name
open(p,'w').write(s)
for o in order: print(o,have.get((False,)+o),have.get((True,)+o))
