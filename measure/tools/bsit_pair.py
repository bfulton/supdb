#!/usr/bin/env python3
"""bsit_pair.py DIR NAME: read one sitting of each binary (NAME-H1, NAME-C1,
supdb column A in both) rep by rep. Lists the timed cells where every rep
of the head's lies on one side of every rep of C0's, for supdb, with the
control (LMDB, the same code in both binaries) beside each."""
import re, sys, statistics as st
def reps(path):
    out, cur = {}, None
    for ln in open(path, errors="replace"):
        m = re.match(r"^(\S+) (\S+) by rep", ln)
        if m: cur = (m.group(1), m.group(2)); out[cur] = ([], []); continue
        p = ln.split()
        if cur and len(p) >= 4 and p[0] == "rep":
            try: out[cur][0].append(float(p[2])); out[cur][1].append(float(p[3]))
            except ValueError: pass
        elif not ln.strip(): cur = None
    return out
d, n = sys.argv[1], sys.argv[2]
H, C = reps("%s/%s-H1.out" % (d, n)), reps("%s/%s-C1.out" % (d, n))
def side(a, b): return 1 if min(a) > max(b) else (-1 if max(a) < min(b) else 0)
def timed(q): return "_per_s" in q or q in ("p99_us",) or q.endswith("per_byte")
def stepped(w, q): return w.startswith("ycsb") or (w == "load" and q == "device_bytes_per_byte")
print("%s: head sitting H1 against C0 sitting C1, supdb first in both, by rep" % n)
for k in sorted(H):
    if k not in C or not timed(k[1]) or k[0] in ("prime", "bound-start"): continue
    hs, hl = H[k]; cs, cl = C[k]
    if not hs or not cs or st.median(cs) == 0: continue
    r = st.median(hs) / st.median(cs); sd = side(hs, cs)
    rl = st.median(hl) / st.median(cl) if hl and cl and st.median(cl) else float("nan"); sl = side(hl, cl) if hl and cl else 0
    print("  %-13s %-26s supdb %6.3fx%s  [%s | %s]   lmdb %6.3fx%s%s" % (k[0], k[1], r, "*" if sd else " ",
          " ".join("%.3g" % x for x in hs), " ".join("%.3g" % x for x in cs), rl, "*" if sl else " ", "  stepped" if stepped(*k) else ""))
