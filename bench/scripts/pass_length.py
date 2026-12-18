#!/usr/bin/env python3
"""How long the banked rows' timed passes lasted, and what a minimum costs.

A row records each rate cell's samples and, before the minimum a pass
lasts (`run::MIN_PASS_SECS`), not the pass's seconds; but the count of
operations each pass made is its rung's, so a rep's seconds are the count
over the rep's rate. Two tables from that:

  length  each cell's slowest rep over its median, binned by the pass's
          length (the count over the median rate), as quantiles over every
          cell of every row read: what a longer pass buys
  cost    for one row, the seconds a rep of it would gain if every pass
          shorter than the minimum lasted it, summed over arms and rungs,
          by workload and by the quick gate's slices
          (`scripts/quick-slices.txt`): what it costs

    python3 scripts/pass_length.py length [--runs runs] [--scale quick]
    python3 scripts/pass_length.py cost ROW.json [--min-ms 100]

A row that records seconds (`secs`) is read by them, and its counts are not
inferred. The counts are the in-core plan's (`run.rs`): the loads `size`
keys; the read pass `size` reads, the threaded reads `size` a thread; the
scan pass `size / 100` scans of a hundred, the threaded scans and
`scan-mixed` `size` a thread; a mix `max(size / 6, 1000)`; a lag point's
scans the scan pass's, its burst its share of `size`; the threaded mixes
`size` a thread. A bounded row's divided counts are not modelled, and its
cells are left out.
"""

import argparse
import collections
import glob
import json
import math
import os
import re
import statistics
import sys


def count(workload, quantity, size):
    """The operations a pass made at a rung, in the quantity's units, or
    None for a quantity that is no pass's rate."""
    m = re.search(r"_(\d+)t$", quantity)
    threads = int(m.group(1)) if m else 1
    if workload in ("load", "load-shuffled") and quantity == "ops_per_s":
        return size
    if workload == "read" and quantity.startswith("reads_per_s"):
        return size * threads
    if workload == "scan" and quantity.startswith("entries_per_s"):
        return size * threads * (100 if m else 1)
    if workload == "scan-mixed" and quantity.startswith("entries_per_s"):
        return size * threads * 100
    if workload.startswith("ycsb") and quantity == "ops_per_s":
        return max(size // 6, 1000)
    if workload == "scan-lag" and quantity.startswith("entries_per_s"):
        return size
    if workload == "scan-lag" and quantity.startswith("updates_per_s"):
        pct = int(re.search(r"lag(\d+)pct", quantity).group(1))
        return size * pct // 100
    if workload.startswith("threads-") and quantity.startswith("ops_per_s"):
        return size * threads
    return None


def seconds(row):
    """Each pass's seconds a rep, by (workload, quantity, size, arm): the
    count over the rate."""
    out = {}
    for m in row["measurements"]:
        size = m.get("size")
        if size is None:
            continue
        n = count(m["workload"], m["quantity"], size)
        if n is None:
            continue
        secs = [n / x for x in m["samples"] if x and x > 0]
        if secs:
            out[(m["workload"], m["quantity"], size, m["arm"])] = secs
    return out


def bounded(row):
    return row.get("machine", {}).get("mem_limit_bytes") is not None


def records_seconds(row):
    return any(re.fullmatch(r"secs(_\d+t|_lag\d+pct)?", m["quantity"]) for m in row["measurements"])


def length(args):
    bins = collections.defaultdict(list)
    rows = 0
    for path in sorted(glob.glob(os.path.join(args.runs, args.scale, "*.json"))):
        row = json.load(open(path))
        if bounded(row) or records_seconds(row):
            continue
        rows += 1
        for secs in seconds(row).values():
            if len(secs) < 5:
                continue
            med = statistics.median(secs)
            bins[math.floor(math.log10(med * 1e3) * 4)].append(max(secs) / med)
    print(f"{rows} rows of {args.scale}; a cell's slowest rep over its median, by the pass's length")
    print(f"{'pass ms':>21}  {'cells':>6}  {'p50':>5}  {'p90':>5}  {'p99':>5}")
    for b in sorted(bins):
        r = sorted(bins[b])
        q = lambda p: r[min(len(r) - 1, int(p * len(r)))]
        lo, hi = 10 ** (b / 4), 10 ** ((b + 1) / 4)
        print(f"{lo:9.2f} - {hi:9.2f}  {len(r):6d}  {q(.5):5.2f}  {q(.9):5.2f}  {q(.99):5.2f}")
    return 0


def slices(path):
    out = []
    for line in open(path):
        if line.strip() and not line.startswith("#"):
            name, bottom, top, arms = line.split()
            out.append((name, int(bottom), int(top), arms.split(",")))
    return out


def cost(args):
    row = json.load(open(args.row))
    floor = args.min_ms / 1e3
    now = collections.Counter()
    gain = collections.Counter()
    short = collections.Counter()
    cells = collections.Counter()
    by_slice_now = collections.Counter()
    by_slice_gain = collections.Counter()
    sl = slices(os.path.join(os.path.dirname(os.path.abspath(__file__)), "quick-slices.txt"))
    for (workload, _, size, arm), secs in seconds(row).items():
        d = statistics.median(secs)
        now[workload] += d
        gain[workload] += max(0.0, floor - d)
        cells[workload] += 1
        short[workload] += d < floor
        for name, bottom, top, arms in sl:
            if bottom <= size <= top and arm in arms:
                by_slice_now[name] += d
                by_slice_gain[name] += max(0.0, floor - d)
    print(f"{args.row}: a rep at a minimum of {args.min_ms} ms, seconds summed over arms and rungs")
    print(f"{'workload':20} {'cells':>5} {'short':>5} {'timed now':>10} {'gained':>8}")
    for w in sorted(now):
        print(f"{w:20} {cells[w]:5d} {short[w]:5d} {now[w]:10.1f} {gain[w]:8.1f}")
    print(f"{'total':20} {sum(cells.values()):5d} {sum(short.values()):5d} {sum(now.values()):10.1f} {sum(gain.values()):8.1f}")
    print("by the quick gate's slices, a process of one rep:")
    for name, *_ in sl:
        print(f"  {name:14} timed now {by_slice_now[name]:7.1f}  gained {by_slice_gain[name]:6.1f}")
    return 0


def main():
    here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = p.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("length")
    a.add_argument("--runs", default=os.path.join(here, "runs"))
    a.add_argument("--scale", default="quick")
    b = sub.add_parser("cost")
    b.add_argument("row")
    b.add_argument("--min-ms", type=float, default=100.0)
    args = p.parse_args()
    return length(args) if args.cmd == "length" else cost(args)


if __name__ == "__main__":
    sys.exit(main())
