import sys, glob, re, statistics as st
# pairread.py PREFIX: per cell, supdb-cipher's rate in each run by binary, its
# median, and the head/base ratio of medians; beside it the same for supdb (control)
pre = sys.argv[1]
runs = {}
for f in sorted(glob.glob(pre + '-*.out')):
    b = f.rsplit('-', 1)[1][:-4]
    for line in open(f):
        if line.startswith('count') or not re.search(r'(ops_per_s|reads_per_s|entries_per_s|updates_per_s)', line):
            continue
        p = line.split()
        cell = p[0] + ' ' + p[1]
        a, c = float(p[2]), float(p[3])
        runs.setdefault(cell, {'base': [], 'head': []})[b].append((a, c))
print(f"{'cell':40s} {'cipher base':>12s} {'cipher head':>12s} {'h/b':>6s}  {'plain h/b':>9s}  cipher reps base | head")
for cell, d in runs.items():
    cb = [x[1] for x in d['base']]; ch = [x[1] for x in d['head']]
    ab = [x[0] for x in d['base']]; ah = [x[0] for x in d['head']]
    if not cb or not ch:
        continue
    r = st.median(ch) / st.median(cb); rc = st.median(ah) / st.median(ab)
    fmt = lambda v: ' '.join(f'{x/1e6:.2f}' for x in v)
    print(f"{cell:40s} {st.median(cb)/1e6:12.3f} {st.median(ch)/1e6:12.3f} {r:6.3f}  {rc:9.3f}  {fmt(cb)} | {fmt(ch)}")
