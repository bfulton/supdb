import sys, re, math
# cells.py OLD NEW thr PREFIX : PREFIX-{1,2}.out, gain of NEW over OLD (above 1 is better for NEW)
old, new, thr, pre = sys.argv[1], sys.argv[2], float(sys.argv[3]), sys.argv[4]
def read(f):
    out, cols = {}, None
    for l in open(f):
        p = l.split()
        if p[:1] == ['quantity']: cols = p[1:3]; continue
        if cols and len(p) >= 5:
            w, q = p[0], p[1]
            try: a, b = float(p[2]), float(p[3])
            except ValueError: continue
            v = dict(zip(cols, (a, b)))
            out[(w, q)] = (v[old], v[new], p[5] if len(p) > 5 else '')
    return out
def direction(w, q):
    b = re.sub(r'_upd\w*pct$|_[123]t$', '', q)
    if 'per_s' in b: return 1
    if b in ('majfaults_per_op','refaults_per_op'): return -1
    if b.endswith('_us') or b.startswith('cpu_us') or b == 'us_per_page' or 'bytes_per' in b or b.startswith('bytes_on') or b.startswith('weighted_ms'): return -1
    if w == 'lag-burst' and b == 'secs': return -1
    return 0
s1, s2 = read(pre + '-1.out'), read(pre + '-2.out')
rows, n = [], 0
for k in s1:
    d = direction(*k)
    if not d or k not in s2: continue
    g = []
    for s in (s1, s2):
        o, nw = s[k][0], s[k][1]
        if o <= 0 or nw <= 0: break
        g.append(nw / o if d > 0 else o / nw)
    if len(g) != 2: continue
    n += 1
    m = math.sqrt(g[0] * g[1])
    if (g[0] > 1 + thr and g[1] > 1 + thr) or (g[0] < 1 / (1 + thr) and g[1] < 1 / (1 + thr)):
        rows.append((m, k, g, s1[k], s2[k]))
print(f'{n} judged cells; {len(rows)} agree past {thr:.0%}')
for m, k, g, a, b in sorted(rows):
    print(f'{m:6.3f}  {k[0]:18} {k[1]:28} sit1 {g[0]:.3f} sit2 {g[1]:.3f}   {old} {a[0]:.6g}/{b[0]:.6g}  {new} {a[1]:.6g}/{b[1]:.6g}')
