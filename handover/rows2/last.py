#!/usr/bin/env python3
"""last.py DIR... [--all] [--kind REGEX] [--flat]: what the release's engine does beside another version's, out of the tables msg010.py's runs
leave (NAME-SIZE-1.out and -2.out, the second sitting with the arms the other way round). One line a kind of cell and quantity, with the ratio
of the release over the other at each size, as the geometric mean of the two sittings, turned so that above 1 the release is the better one.
A ratio followed by * is resolved: both sittings on one side by a twentieth or more and ten of the twelve pairs of runs with them. Without
--all only the kinds with a resolved cell are listed. --flat prints each resolved cell on a line of its own with its values."""
import glob, math, os, re, sys
args = [a for a in sys.argv[1:] if not a.startswith('--')]
ALL = '--all' in sys.argv; FLAT = '--flat' in sys.argv
RX = re.compile(sys.argv[sys.argv.index('--kind') + 1]) if '--kind' in sys.argv else re.compile('')
if '--kind' in sys.argv: args.remove(sys.argv[sys.argv.index('--kind') + 1])
ROW = re.compile(r'(.+?)\s+([\d.]+)\s+([\d.]+)\s+([\d.]+|NaN|inf)x\s+(\d+)/(\d+)\s+([\d.]+)')
def table(p):
    out = {}
    for l in open(p):
        m = ROW.match(l)
        if m: out[re.sub(r'\s+', ' ', m.group(1).strip())] = (float(m.group(2)), float(m.group(3)), int(m.group(5)), int(m.group(6)))
    return out
def better(q):
    """+1 where more is better, -1 where less is, 0 for a quantity that is neither."""
    w, n = q.split(' ', 1)
    if w in ('count', 'bound-start', 'machine', 'prime', 'cpu'): return 0
    if re.search(r'_per_s', n): return 1
    if re.search(r'(_us|_ms)(_|$)|^weighted_ms|bytes_per_byte', n) or (w == 'lag-burst' and n.startswith('secs_upd')): return -1
    return 0
cells = {}
for d in args:
    for p in sorted(glob.glob(os.path.join(d, '**', '*-1.out'), recursive=True)):
        m = re.match(r'(.*)-(\d+)-1\.out$', os.path.basename(p))
        q = p[:-5] + '2.out'
        if not m or not os.path.exists(q): print('one sitting alone:', p, file=sys.stderr); continue
        name, size = m.group(1), int(m.group(2))
        first = open(p).read(600)
        if '-020' not in first: continue
        a, b = table(p), table(q)
        if not a or not b: print('an empty table:', p, file=sys.stderr); continue
        part = re.sub(r'^(sync|nosync|b\d+|[a-d]-(?:nosync|sync|bound))(-?ids)?.*', lambda k: k.group(1).split('-')[-1] + (' ids' if k.group(2) else ''), name)
        for k in a:
            s = better(k)
            if not s or k not in b or not RX.search(k): continue
            o1, n1, w1, t1 = a[k]; n2, o2, w2, t2 = b[k]
            if min(o1, n1, o2, n2) <= 0: continue
            r1, r2 = (n1 / o1) ** s, (n2 / o2) ** s
            up = (w1 if s > 0 else t1 - w1) + (t2 - w2 if s > 0 else w2)
            cells.setdefault(k, {})[(part, size)] = (math.sqrt(r1 * r2), r1, r2, up, t1 + t2, math.sqrt(o1 * o2), math.sqrt(n1 * n2))
def state(c):
    g, r1, r2, up, t, *_ = c
    if min(r1, r2) >= 1.05 and up * 12 >= 10 * t: return 1
    if max(r1, r2) <= 1 / 1.05 and up * 12 <= 2 * t: return -1
    return 0
n = {1: 0, 0: 0, -1: 0}
for k in sorted(cells):
    for c in cells[k].values(): n[state(c)] += 1
short = lambda z: f'{z//1000000}M' if z >= 1000000 else f'{z//1000}k'
if FLAT:
    for want, word in ((1, 'FASTER'), (-1, 'SLOWER')):
        print(word)
        for k in sorted(cells):
            for (part, size), c in sorted(cells[k].items()):
                if state(c) == want: print(f'  {k:<40}{part:<12}{short(size):>5}  {c[0]:5.2f}  ({c[1]:.2f} {c[2]:.2f}, {c[3]}/{c[4]})  {c[5]:g} -> {c[6]:g}')
else:
    for k in sorted(cells):
        if not ALL and not any(state(c) for c in cells[k].values()): continue
        parts = {}
        for (part, size), c in cells[k].items(): parts.setdefault(part, []).append((size, c))
        for part in sorted(parts):
            if not ALL and not any(state(c) for _, c in parts[part]): continue
            print(f'{k:<40}{part:<12}' + '  '.join(f'{short(z)} {c[0]:.2f}{"*" if state(c) else " "}' for z, c in sorted(parts[part])))
print(f'cells: {sum(n.values())}, resolved faster {n[1]}, resolved slower {n[-1]}, level {n[0]}')
