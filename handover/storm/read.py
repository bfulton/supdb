"""read.py OUTDIR...: every store of storm.sh's runs, a (the branch) and b (main's rule), with what its counters say behind the whole rewrite."""
import sys, re, glob, os, statistics as st
rows = []
def num(s): return float(s)
for d in sys.argv[1:]:
    for f in sorted(glob.glob(d + '/*.out')):
        m = re.match(r'([ab])-(\d+)\.out', os.path.basename(f))
        if not m: continue
        q = {}
        for l in open(f):
            p = l.split()
            if len(p) >= 4 and p[0] in ('lag-burst', 'scan-lag'):
                try: q[p[0] + ' ' + p[1]] = (num(p[2]), num(p[3]))
                except ValueError: pass
        if 'scan-lag entries_per_s_upd100pct' not in q:
            print('no table in', f); continue
        mem = {}
        for l in open(f[:-3] + 'err', errors='replace'):
            m2 = re.match(r'(lagmem|lagdev|lagcounters|lagcensus|lagburst) \S+ (\d+) (.*)', l)
            if m2: mem.setdefault((m2[1], int(m2[2])), []).append(m2[3])
        for arm in (0, 1):
            g = lambda c: q.get(c, (float('nan'),) * 2)[arm]
            r = dict(dir=d, build=m[1], run=int(m[2]), arm=arm, secs=g('lag-burst secs_upd100pct'), bg=g('lag-burst bg_read_bytes_per_op_upd100pct'),
                     scans=g('scan-lag entries_per_s_upd100pct') / 1e6, ref=g('scan-lag refaults_per_op_upd100pct'), w=g('scan-lag weighted_ms_upd100pct'),
                     one=g('lag-burst secs_upd1pct'), ten=g('lag-burst secs_upd10pct'))
            for k in ('lagmem', 'lagdev'):
                t = mem.get((k, 100), [])
                if len(t) == 2:
                    for a, b in re.findall(r'(\w+) ([\d.]+)', t[arm]): r[k + '.' + a] = float(b)
            t = mem.get(('lagcounters', 100), [])
            if len(t) == 2:
                for a, pat in (('built_up', r'built up (\d+)'), ('built_eng', r'built up \d+ eng (\d+)'), ('merges', r'merges (\d+)'), ('pieces', r'pieces (\d+)'), ('unsealed', r'unsealed (\d+)')):
                    x = re.search(pat, t[arm]); r[a] = float(x[1]) if x else float('nan')
            rows.append(r)
import json
json.dump(rows, open('/tmp/claude-0/s/421441576544/scratchpad/storm/rows.json', 'w'))
for b in 'ab':
    R = [r for r in rows if r['build'] == b]
    if not R: continue
    storm = [r for r in R if r['ref'] >= 3]
    slow = [r for r in R if r['bg'] >= 100]
    med = lambda k, s=R: st.median(r[k] for r in s) if s else float('nan')
    print(f"{b}: {len(R)} stores; storms {len(storm)} ({100*len(storm)/len(R):.0f}%), slow rewrites {len(slow)} ({100*len(slow)/len(R):.0f}%), storms among the slow {sum(r in slow for r in storm)}; medians: rewrite {med('secs'):.2f} s, scans {med('scans'):.2f} M/s, 1% {med('one'):.3f} s, 10% {med('ten'):.3f} s, weighted {med('w'):.0f} ms")
    for name, s in (('storms', storm), ('slow, no storm', [r for r in slow if r not in storm]), ('fast', [r for r in R if r not in slow and r not in storm])):
        keys = ['secs', 'scans', 'ref', 'lagmem.anon_mb', 'lagmem.cache_mb', 'lagmem.forms_mb', 'lagdev.cache_mb', 'built_up', 'built_eng', 'merges', 'pieces', 'unsealed']
        if s: print('   ', f'{name} ({len(s)}):', ', '.join(f"{k} {st.median([r.get(k, float('nan')) for r in s]):.4g}" for k in keys))
