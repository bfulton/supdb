#!/usr/bin/env python3
"""Read one set of alternated bounded sittings (measure/tools/bsit.sh).

  bsit_read.py DIR NAME        # DIR/NAME-{H1,C1,C2,H2}.out

Each table is `bench ab` of supdb beside lmdb-nordahead; H is the head's
binary, C is C0's; in sittings 1 supdb is column A, in sittings 2 column B.
For every quantity this prints the arm's median in each of the four
sittings and lists the cells where both of the head's medians lie on one
side of both of C0's, for supdb and, as the control, for LMDB (whose code
is the same in both binaries: where it moved, the sitting did).
The cells pull request #49 stepped (the mixes, the load's device bytes) are
marked and left out of the lists.
"""
import sys


def table(path):
    out = {}
    for ln in open(path, errors="replace").read().splitlines():
        p = ln.split()
        if len(p) < 5 or p[0] in ("count", "quantity", "rep", "prime", "bound-start"):
            continue
        if not p[4].endswith("x"):
            continue
        try:
            out[(p[0], p[1])] = (float(p[2]), float(p[3]))
        except ValueError:
            pass
    return out


def better_high(q):
    return "_per_s" in q


def stepped(w, q):
    return w.startswith("ycsb") or (w == "load" and q == "device_bytes_per_byte")


def main(d, name):
    t = {s: table("%s/%s-%s.out" % (d, name, s)) for s in ("H1", "C1", "C2", "H2")}
    keys = sorted(set.intersection(*(set(x) for x in t.values())))
    rows = []
    for k in keys:
        sup = {"H1": t["H1"][k][0], "C1": t["C1"][k][0], "C2": t["C2"][k][1], "H2": t["H2"][k][1]}
        lm = {"H1": t["H1"][k][1], "C1": t["C1"][k][1], "C2": t["C2"][k][0], "H2": t["H2"][k][0]}
        rows.append((k, sup, lm))

    def verdict(v):
        h, c = (v["H1"], v["H2"]), (v["C1"], v["C2"])
        if any(x != x for x in h + c) or min(c) <= 0 and max(c) <= 0 and max(h) <= 0:
            return None, 0
        mc = (c[0] + c[1]) / 2
        r = ((h[0] + h[1]) / 2) / mc if mc else float("inf")
        if min(h) > max(c):
            return r, 1
        if max(h) < min(c):
            return r, -1
        return r, 0

    print("%s: supdb's medians by sitting, H1 C1 C2 H2, and LMDB's" % name)
    moved = []
    for k, sup, lm in rows:
        w, q = k
        rs, ss = verdict(sup)
        rl, sl = verdict(lm)
        if rs is None:
            continue
        mark = " stepped" if stepped(w, q) else ""
        timed = "_per_s" in q or q.endswith("_us") or q.endswith("_ms") or "per_byte" in q
        if timed:
            print("  %-13s %-28s supdb %10.4g %10.4g %10.4g %10.4g  %6.3fx%s | lmdb %10.4g %10.4g %10.4g %10.4g  %s%s" % (
                w, q, sup["H1"], sup["C1"], sup["C2"], sup["H2"], rs, "*" if ss else " ",
                lm["H1"], lm["C1"], lm["C2"], lm["H2"], ("%6.3fx%s" % (rl, "*" if sl else " ")) if rl is not None else "", mark))
        if ss and not stepped(w, q):
            moved.append((k, rs, ss, rl, sl))
    print()
    print("supdb cells where both head sittings lie on one side of both C0 sittings (head over C0; stepped cells left out):")
    for k, rs, ss, rl, sl in moved:
        w, q = k
        timed = "_per_s" in q or q.endswith("_us") or q.endswith("_ms") or "per_byte" in q
        hib = better_high(q)
        word = "better" if (rs > 1) == hib else "worse"
        ctl = "" if rl is None else "  control lmdb %.3fx%s" % (rl, " (apart too, same way: the sitting's)" if sl == ss else (" (apart, other way)" if sl else ""))
        print("  %-13s %-32s %7.3fx %s%s%s" % (w, q, rs, word, "" if timed else " (a count)", ctl))
    print("  %d cells" % len(moved))


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
