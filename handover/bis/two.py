"""two.py DIR PREFIX SIZE [REGEX]: 0.2.0's cells over 0.1.0's in both sittings, with the values of each, and in how many reps 0.2.0 was above."""
import re, sys
d, pre, size = sys.argv[1:4]; rx = sys.argv[4] if len(sys.argv) > 4 else '.'
def rows(p):
    out = {}
    for l in open(p):
        m = re.match(r'(.+?)\s+([\d.]+)\s+([\d.]+)\s+([\d.]+|NaN|inf)x\s+(\d+)/(\d+)\s+([\d.]+)', l)
        if m: out[re.sub(r'\s+', ' ', m.group(1).strip())] = (float(m.group(2)), float(m.group(3)), int(m.group(5)), int(m.group(6)))
    return out
a, b = rows(f"{d}/{pre}-{size}-1.out"), rows(f"{d}/{pre}-{size}-2.out")
for k in a:
    if k not in b or not re.search(rx, k): continue
    o, n, w, t = a[k]; n2, o2, w2, t2 = b[k]; w2 = t2 - w2
    if not (o and o2): continue
    print(f"{k:<46}{o:>12g}{n:>12g}{n/o:6.2f} |{o2:>12g}{n2:>12g}{n2/o2:6.2f} {w+w2:>3}/{t+t2}")
