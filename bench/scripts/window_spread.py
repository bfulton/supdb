#!/usr/bin/env python3
"""window_spread.py [SCALE]: how far the series' own history moves a cell
with nothing changed, the reason the series' gate is no gate of a tenth.

For every row of SCALE (default quick) under `runs/` with three or more
rows of its class before it, each engine cell's median over the median of
its window's medians (the ten rows before it, as `bench gate` takes them),
rates only; then the same divided by the row's own comparators' factor,
the median of its comparator cells' ratios, which takes out a host that
moved the whole row. Prints, a row at a time, the share of engine cells
under 0.9 of their window both ways; the three classes with the most rows.
"""
import collections
import glob
import json
import math
import statistics as st
import sys

scale = sys.argv[1] if len(sys.argv) > 1 else "quick"
COMP = ("lmdb", "rocksdb", "faster")
rows = []
for f in sorted(glob.glob(f"runs/{scale}/*.json")):
    r = json.load(open(f))
    m = r["machine"]
    # The class as the gate keys it (`Row::class`): memory to the nearest
    # power of two of GiB, the bound, and the shape of the keys and values.
    mem_gb = 2 ** round(math.log2(m["mem_total_kb"] / 1048576))
    cls = (m["arch"], m["cpu_model"], m["cpus"], mem_gb, m.get("virtualised"), m.get("mem_limit_bytes"),
           r.get("keys"), r.get("value_size"), r.get("compress"))
    rows.append((cls, r))
for cls, _ in collections.Counter(c for c, _ in rows).most_common(3):
    R = [r for c, r in rows if c == cls]
    print(f"{cls[1]}: {len(R)} rows")
    for i in range(3, len(R)):
        idx = {}
        for w in R[max(0, i - 10) : i]:
            for m in w["measurements"]:
                idx.setdefault((m["workload"], m["arm"], m.get("size"), m["quantity"]), []).append(st.median(m["samples"]))
        comp, eng = [], []
        for m in R[i]["measurements"]:
            k = (m["workload"], m["arm"], m.get("size"), m["quantity"])
            if k in idx and len(idx[k]) >= 3 and m["quantity"].endswith("_per_s") and m["arm"] != "floor":
                x = st.median(m["samples"]) / st.median(idx[k])
                (comp if m["arm"].startswith(COMP) else eng).append(x)
        if not eng:
            continue
        host = st.median(comp) if comp else 1.0
        raw = sum(x < 0.9 for x in eng) / len(eng)
        adj = sum(x / host < 0.9 for x in eng) / len(eng)
        print(f"  {R[i]['utc']} {R[i]['sha'][:7]}  host {host:.3f}  under 0.9: {raw:.2f} as read, {adj:.2f} after the comparators' factor")
