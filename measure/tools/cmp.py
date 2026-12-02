#!/usr/bin/env python3
"""Read one row of the suite beside the baseline's row of the same class.

  cmp.py OURS.json [--c0 C0.json] [--floor PAIRS_DIR NAME]

Prints, for OURS: the machine's class fields, then

  (a) the cells where a comparator of the same guarantee leads the
      guarantee's own supdb arm in OURS, every rep of the comparator on
      the better side of every rep of the arm (each an open target);

and, with --c0, against the baseline's row cell by cell
(arm, rung, workload, quantity), ours over C0's by the medians:

  (b) the cells that got worse, (c) the cells that got better,

each split into the cells that stand and the cells withheld because a
comparator of the same rung, workload and quantity moved the same way
with every rep apart (the gate's control, `bench/DESIGN.md`, "The
machine is judged first"), a cell listed only where the ratio is past the noise floor W of its
(rung, workload, quantity) and every rep of one row lies on one side of
every rep of the other. The floor is the baseline's: `bench ab --arms
supdb,supdb` in two sittings (PAIRS_DIR/NAME-<rung>-{1,2}.out), the four
medians identical code read; W is their greatest over their least. An
arm other than `supdb` is read against supdb's floor, and a cell with no
floor is listed apart, by its reps alone.

The cells whose definition pull request #49 moved are named as stepped
and are in neither list: every mix of both families (the read-through
before each, `run::rewarm`), `read-cold` (new), and the load's
`device_bytes_per_byte` (read at the device).

Two rows are two runs on two days. The comparators' own cells and the
floors, printed first, are the control: a comparator's code is the same
in both rows, so where they moved the machine moved.
"""
import json
import re
import statistics
import sys

COMPARATOR = re.compile(r"^(lmdb|rocksdb|faster)")
OWN = {"durable": ["supdb"], "buffered": ["supdb-ingest"], "memory": ["supdb-heldnoframes", "supdb-heldpart"]}
FLOORS = {"wal-floor", "scan-floor", "mem-floor", "page-floor", "seek-floor", "seek-floor-again"}
AUDIT = {"bound-start"}
COUNT_BASES = ("read_bytes_per_op", "majfaults_per_op", "bg_read_bytes_per_op", "refaults_per_op", "read_us_per_io")


def higher_is_better(q):
    """gate::higher_is_better, by the quantity's name."""
    if any(q == b or q.startswith(b + "_") for b in COUNT_BASES):
        return False
    if q in ("p50_us", "p99_us", "device_bytes_per_byte", "bytes_on_disk_per_byte", "open_ms", "first_read_us",
             "unrecovered_batches", "group_bytes", "process_bytes"):
        return False
    if "_per_s" in q or q == "room_above_bytes":
        return True
    if q.endswith("_us") or q.endswith("_ms"):
        return False
    return None


def stepped(workload, quantity):
    if workload.startswith("ycsb-") or workload.startswith("ycsbs-"):
        return "read-through before each mix family"
    if workload == "read-cold":
        return "new cell"
    if workload == "load" and quantity == "device_bytes_per_byte":
        return "read at the device"
    return None


def cells(row):
    out = {}
    for m in row["measurements"]:
        s = [x for x in m.get("samples", []) if x is not None and x == x]
        if not s:
            continue
        out[(m.get("arm") or "floor", m.get("size"), m["workload"], m["quantity"])] = (s, m.get("guarantee"))
    return out


def med(s):
    return statistics.median(s)


def klass(row):
    m = row["machine"]
    b = m.get("mem_limit_bytes")
    return "%s, %d CPUs, %d kB%s, keys %s, scale %s, sha %s" % (
        m["cpu_model"], m["cpus"], m["mem_total_kb"], ", bound %d MiB" % (b >> 20) if b else "",
        str(row.get("keys") or "numbered").lower(), row["scale"], row["sha"][:8])


def read_floor(pairs_dir, name, sizes):
    """{(size, workload, quantity): (lo, hi)} over the 2S medians."""
    floor = {}
    for size in sizes:
        meds = {}
        for sitting in (1, 2):
            path = "%s/%s-%d-%d.out" % (pairs_dir, name, size, sitting)
            try:
                lines = open(path).read().splitlines()
            except OSError:
                continue
            for ln in lines:
                p = ln.split()
                if len(p) < 5 or p[0] in ("count", "quantity", "rep"):
                    continue
                try:
                    a, b = float(p[2]), float(p[3])
                except ValueError:
                    continue
                if not p[4].endswith("x"):
                    continue
                meds.setdefault((p[0], p[1]), []).extend([a, b])
        for (w, q), v in meds.items():
            v = [x for x in v if x == x]
            if len(v) >= 4:
                floor[(size, w, q)] = (min(v), max(v))
    return floor


def side(ours, theirs):
    """+1 where every rep of ours is above every rep of theirs, -1 below, 0 where they overlap."""
    if min(ours) > max(theirs):
        return 1
    if max(ours) < min(theirs):
        return -1
    return 0


def fmt(x):
    return "%.4g" % x


def main(argv):
    ours_path = argv[1]
    c0_path = floor_dir = floor_name = None
    i = 2
    while i < len(argv):
        if argv[i] == "--c0":
            c0_path = argv[i + 1]
            i += 2
        elif argv[i] == "--floor":
            floor_dir, floor_name = argv[i + 1], argv[i + 2]
            i += 3
        else:
            sys.exit("cmp.py: unknown argument " + argv[i])
    ours_row = json.load(open(ours_path))
    ours = cells(ours_row)
    print("ours: %s" % klass(ours_row))
    print("  %s" % ours_path)
    killed = ours_row.get("killed") or []
    print("  kills: %d; later sittings: %d" % (len(killed), len(ours_row.get("resumptions") or [])))

    # (a) comparators ahead of the guarantee's own arm, in this row alone.
    print()
    print("(a) cells where a comparator leads the guarantee's own arm in this row, all reps apart")
    print("    comparator over arm by the medians; each is an open target")
    a_rows = []
    by_key = {}
    for (arm, size, w, q), (s, g) in ours.items():
        by_key.setdefault((g, size, w, q), {})[arm] = s
    for (g, size, w, q), arms in sorted(by_key.items(), key=lambda kv: (str(kv[0][0]), kv[0][1] or 0, kv[0][2], kv[0][3])):
        if g not in OWN or w in FLOORS or w in AUDIT:
            continue
        hib = higher_is_better(q)
        if hib is None:
            continue
        for own in OWN[g]:
            if own not in arms:
                continue
            for comp, cs in arms.items():
                if not COMPARATOR.match(comp):
                    continue
                sd = side(cs, arms[own])
                if sd == 0:
                    continue
                if (sd > 0) == hib:
                    mo, mc = med(arms[own]), med(cs)
                    r = mc / mo if mo else float("inf")
                    a_rows.append((own, comp, size, w, q, r, mo, mc))
    for own, comp, size, w, q, r, mo, mc in a_rows:
        print("    %-18s %-22s %9d %-17s %-28s %8.3fx  (%s against %s)" % (own, comp, size, w, q, r, fmt(mc), fmt(mo)))
    print("    %d cells" % len(a_rows))

    if not c0_path:
        return
    c0_row = json.load(open(c0_path))
    c0 = cells(c0_row)
    print()
    print("C0:   %s" % klass(c0_row))
    print("  %s" % c0_path)
    mo_, mc_ = ours_row["machine"], c0_row["machine"]
    same = all(mo_.get(k) == mc_.get(k) for k in ("arch", "cpu_model", "cpus", "mem_total_kb", "virtualised", "mem_limit_bytes")) \
        and str(ours_row.get("keys") or "numbered").lower() == str(c0_row.get("keys") or "numbered").lower() \
        and ours_row["scale"] == c0_row["scale"]
    print("  same class, scale, key shape and bound: %s" % ("yes" if same else "NO -- no verdict below is one"))

    sizes = sorted({k[1] for k in ours if k[1]})
    floor = read_floor(floor_dir, floor_name, sizes) if floor_dir else {}
    print("  floor: %s, %d cells" % ((floor_dir + "/" + floor_name) if floor_dir else "none", len(floor)))

    print()
    print("control 1, the floors (ours over C0's by the medians):")
    for k in sorted(k for k in ours if k[2] in FLOORS and k in c0):
        print("    %-18s %-14s %8.3fx  (%s against %s)" % (k[2], k[3], med(ours[k][0]) / med(c0[k][0]), fmt(med(ours[k][0])), fmt(med(c0[k][0]))))

    worse, better, nofloor, stepped_n, under, overlap, within = [], [], [], {}, 0, 0, 0
    comp_ratios = {}
    only_ours = sorted(k for k in ours if k not in c0 and k[2] not in FLOORS and k[2] not in AUDIT)
    only_c0 = sorted(k for k in c0 if k not in ours and k[2] not in FLOORS and k[2] not in AUDIT)
    for k in sorted(ours, key=lambda k: (k[0], k[1] or 0, k[2], k[3])):
        arm, size, w, q = k
        if k not in c0 or w in FLOORS or w in AUDIT:
            continue
        st = stepped(w, q)
        if st:
            stepped_n[st] = stepped_n.get(st, 0) + 1
            continue
        hib = higher_is_better(q)
        if hib is None:
            continue
        so, sc = ours[k][0], c0[k][0]
        mo, mc = med(so), med(sc)
        if mc == 0 and mo == 0:
            within += 1
            continue
        r = mo / mc if mc else float("inf")
        if COMPARATOR.match(arm):
            comp_ratios.setdefault((size, w, q), []).append((arm, r, side(so, sc)))
        f = floor.get((size, w, q))
        sd = side(so, sc)
        if f is None:
            if sd != 0:
                nofloor.append((k, r, mo, mc, hib))
            continue
        lo, hi = f
        W = hi / lo if lo > 0 else float("inf")
        if 1 / W <= r <= W:
            within += 1
            continue
        if sd == 0:
            overlap += 1
            continue
        entry = (k, r, W, mo, mc)
        if (r > 1) == hib:
            better.append(entry)
        else:
            worse.append(entry)

    print()
    print("control 2, the comparators (code no engine change touches), ours over C0's, stepped cells left out:")
    allr = [r for v in comp_ratios.values() for (_, r, _) in v if r == r and r not in (0, float("inf"))]
    rates = [r for (s, w, q), v in comp_ratios.items() if higher_is_better(q) for (_, r, _) in v if r == r and r > 0]
    if rates:
        rs = sorted(rates)
        print("    %d comparator rate cells: median %.3fx, tenth to ninetieth percentile %.3fx to %.3fx, least %.3fx, greatest %.3fx" % (
            len(rs), statistics.median(rs), rs[len(rs) // 10], rs[len(rs) * 9 // 10], rs[0], rs[-1]))
    apart = sum(1 for v in comp_ratios.values() for (_, r, sd) in v if sd != 0)
    print("    %d of %d comparator cells have every rep on one side of C0's" % (apart, len(allr)))

    def comp_note(k):
        v = comp_ratios.get((k[1], k[2], k[3]))
        if not v:
            return ""
        return "  comparators: " + ", ".join("%s %.2fx%s" % (a, r, "" if sd == 0 else "*") for a, r, sd in v)

    def withheld(k, r):
        """The gate's control: a comparator at the same rung, workload and
        quantity moved the same way with every rep apart, so the machine did."""
        return any(sd != 0 and (rc > 1) == (r > 1) for _, rc, sd in comp_ratios.get((k[1], k[2], k[3]), []))

    def show(title, rows, engine_only=True):
        rows = [e for e in rows if bool(COMPARATOR.match(e[0][0])) != engine_only]
        rows.sort(key=lambda e: (e[0][0], e[0][1] or 0, e[0][2], e[0][3]))
        groups = [("", rows)]
        if engine_only:
            groups = [("stands (no comparator of the cell moved the same way with its reps apart)", [e for e in rows if not withheld(e[0], e[1])]),
                      ("withheld (a comparator of the cell moved the same way, reps apart: the machine's)", [e for e in rows if withheld(e[0], e[1])])]
        print()
        print(title)
        for name, part in groups:
            if name:
                print("  %s: %d cells" % (name, len(part)))
            for k, r, W, mo, mc in part:
                small = "  [under a tenth]" if abs(r - 1) < 0.10 else ""
                print("    %-20s %9d %-17s %-28s %8.3fx  floor W %.3f  (%s against %s)%s%s" % (
                    k[0], k[1] or 0, k[2], k[3], r, W, fmt(mo), fmt(mc), small, comp_note(k) if engine_only else ""))
        print("    %d cells" % len(rows))

    show("(b) supdb cells worse than at C0: past the floor, every rep apart (ours over C0's; * marks a comparator cell whose reps are apart too)", worse)
    show("(c) supdb cells better than at C0: past the floor, every rep apart", better)
    show("comparator cells past the floor with every rep apart, worse (the machine's, or the suite's)", worse, engine_only=False)
    show("comparator cells past the floor with every rep apart, better", better, engine_only=False)

    print()
    print("cells with no floor of their own whose reps are all apart (read by the reps alone; ours over C0's):")
    for k, r, mo, mc, hib in nofloor:
        print("    %-20s %9d %-17s %-28s %8.3fx  %s  (%s against %s)" % (
            k[0], k[1] or 0, k[2], k[3], r, "better" if (r > 1) == hib else "worse", fmt(mo), fmt(mc)))
    print("    %d cells" % len(nofloor))
    print()
    print("within the floor: %d cells; past it by the medians with reps overlapping (not resolved): %d" % (within, overlap))
    print("stepped by #49 and not compared: " + "; ".join("%d cells, %s" % (n, s) for s, n in sorted(stepped_n.items())))
    print("cells in ours and not in C0: %d (%s)" % (len(only_ours), ", ".join(sorted({k[2] + " " + k[3] for k in only_ours}))[:400]))
    print("cells in C0 and not in ours: %d (%s)" % (len(only_c0), ", ".join(sorted({k[2] + " " + k[3] for k in only_c0}))[:400]))


if __name__ == "__main__":
    main(sys.argv)
