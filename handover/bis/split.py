"""split.py DIR PREFIX SIZE REGEX: for each later engine paired with 0.1.0, its cell over 0.1.0's in both sittings and in how many reps it was above."""
import re, sys, os, math, glob
d, pre, size, rx = sys.argv[1:5]
def rows(p):
    out = {}
    for l in open(p):
        m = re.match(r'(.+?)\s+([\d.]+)\s+([\d.]+)\s+([\d.]+|NaN|inf)x\s+(\d+)/(\d+)\s+([\d.]+)', l)
        if m: out[re.sub(r'\s+', ' ', m.group(1).strip())] = (float(m.group(2)), float(m.group(3)), int(m.group(5)), int(m.group(6)))
    return out
got = {}
for x in ("7e479bd4b", "60ed0fcf4", "15b5e3a39", "020"):
    for p in glob.glob(f"{d}/{pre}-{x}-{size}-1.out"):
        a, b = rows(p), rows(p[:-6] + "-2.out") if os.path.exists(p[:-6] + "-2.out") else {}
        for k in a:
            if k not in b or not re.search(rx, k): continue
            o, n, w, t = a[k]; n2, o2, w2, t2 = b[k]; w2 = t2 - w2
            if not (o and o2): continue
            got.setdefault(k, {})[x] = f"{n/o:5.2f} {n2/o2:5.2f} {w+w2:>2}/{t+t2:<2}"
print(f"{'':<42}" + "".join(f"{x:<20}" for x in ("7e479bd4b", "60ed0fcf4", "15b5e3a39", "branch")))
for k, v in got.items():
    print(f"{k:<42}" + "".join(f"{v.get(x, ''):<20}" for x in ("7e479bd4b", "60ed0fcf4", "15b5e3a39", "020")))
