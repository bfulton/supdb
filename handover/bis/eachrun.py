"""eachrun.py DIR PREFIX SIZE [REGEX]: each run's two values (old, new) of the cells that match, sitting 1 then sitting 2 of every
run, the ratio new/old of each, and how many of the ratios are above one."""
import glob, re, statistics as st, sys
d, pre, size = sys.argv[1:4]; rx = re.compile(sys.argv[4] if len(sys.argv) > 4 else r'(secs|entries_per_s|refaults_per_op|weighted_ms)_upd(1|10|100)pct$')
def cells(p):
    out = {}
    for l in open(p):
        m = re.match(r'(.+?)\s+([\d.]+)\s+([\d.]+)\s+(?:[\d.]+|NaN|inf)x\s+\d+/\d+', l)
        if m: out[re.sub(r'\s+', ' ', m.group(1).strip())] = (float(m.group(2)), float(m.group(3)))
    return out
got = {}
for i in range(1, 100):
    for s in (1, 2):
        try: c = cells(f"{d}/{pre}-r{i}-{size}-{s}.out")
        except FileNotFoundError: continue
        for k, (a, b) in c.items():
            if rx.search(k): got.setdefault(k, []).append((a, b) if s == 1 else (b, a))
for k, v in got.items():
    r = [b / a for a, b in v if a and b]
    if not r: continue
    print(f"{k}: new/old median {st.median(r):.2f}, above one in {sum(x > 1 for x in r)} of {len(r)}; medians {st.median([a for a, _ in v]):.4g} -> {st.median([b for _, b in v]):.4g}")
    print("   old", ' '.join(f"{a:.4g}" for a, _ in v)); print("   new", ' '.join(f"{b:.4g}" for _, b in v))
