#!/usr/bin/env python3
"""alternate.py: two builds of the suite priced against each other, a
process at a time. The pairing gate's one implementation
(`scripts/check.sh pair` and `quick`, through `bench/scripts/pair-gate.sh`).

    alternate.py run BASE_BIN HEAD_BIN OUT [--first base|head]
                     [--rounds N] [--set VAR=VALUE ...] -- ab|run ARGS...
    alternate.py read OUT1 OUT2 [...]
    alternate.py rows base|head OUT1 [...]
    alternate.py --self-test

`run` is one sitting: --rounds rounds (default 12) of one process of each
binary, the binary --first names first in every round. A process is
`BIN ab ARGS`, whose table goes to OUT/<round>-<base|head>.out, or `BIN
run ARGS`, a row of the series written under OUT/<round>-<base|head>.row
(`--out`), so a pairing covers every arm a row runs. The count of rounds is
fixed before the first is run and no verdict is read before the last: a
sitting that stopped on the first look at which its cells resolved would
have looked as many times as it ran rounds, and its intervals would cover
less than they say. A round whose two processes are already whole is kept,
so a sitting cut by a restart is taken up where it stopped. Every process
starts on a quiet device: the filesystems are synced before it, so what the
one before it left to writeback is not in its commits. Every SUPDB_
variable and glibc's two tunables are scrubbed from both processes'
environments, as `pair.sh` scrubs them, and each --set is given to both, so
an option the suite reads from the environment is the same in both arms.
Its exit is 0 when every round ran, 2 when a process failed.

`read` reads sittings, at least two, with the order flipped between them.
A cell is an arm, a quantity whose direction is known, and a size; its
ratio is head's over base's in the direction the quantity is good (above
one: head is better), taken a round at a time, and its interval is the
order statistics' interval of those ratios' median (`interval`), no
bootstrap. The intervals are family-wise: every cell the read holds is a
test, so each interval is taken at 1 - 0.05/m for m cells, and a pairing
that calls no cell wrong when nothing changed is wrong about one of its
cells at most one time in twenty. A sitting's verdict on a cell:

    within a tenth   the interval lies above 0.9;
    worse            the interval lies below one and the median is 0.9
                     or less: slower, by a tenth or more;
    unresolved       anything else: the rounds cannot tell, including a
                     cell slower by less than a tenth whose interval still
                     reaches 0.9, and a cell with too few rounds for any
                     interval at the family's level.

Across sittings a cell is within a tenth or worse only where every
sitting says so, and unresolved otherwise. The exit is 1 where any cell
is worse, else 3 where any is unresolved, else 0; 2 where a sitting
could not be read, or a cell is not in two sittings of both orders.
Every cell is of the change, the comparators' and the floors' included:
the cells the change cannot reach are the pairing's control (CLAUDE.md).

`rows` prints one build's rows of `run` sittings as one row on stdout,
each cell's samples the rounds' in the order they ran, and every list a
row keeps (its kills, its refusals) the processes' together: the series'
gate reads it against the banked rows as a report of drift, and the
figures are drawn from it. Exit 2 where a sitting holds no whole round of
that build, or its rows are of two commits.
"""
import math
import os
import re
import subprocess
import sys
import json
import glob
import shutil

ROW = re.compile(r"^(\S+ \S+)\s+(-?[\d.]+|NaN|nan)\s+(-?[\d.]+|NaN|nan)\s+")
TENTH = 0.9
EXIT_WORSE, EXIT_ERROR = 1, 2
ALPHA = 0.05


def parse(path):
    """An `ab` table: the arms' names and {quantity: (a, b)}, or none for
    a file that is not a whole table."""
    try:
        with open(path) as f:
            lines = f.read().splitlines()
    except OSError:
        return None, None
    hdr = next((l for l in lines if l.startswith("quantity")), None)
    if hdr is None or not any(" quantities: " in l for l in lines):
        return None, None
    arms = hdr.split()[1:3]
    got = {}
    for line in lines:
        m = ROW.match(line)
        if m:
            got[m.group(1)] = (float(m.group(2)), float(m.group(3)))
    return arms, got


def ab_size(args):
    """The rung an `ab` process ran at, from its arguments (`ab`'s own
    default where none is named)."""
    return int(args[args.index("--size") + 1]) if "--size" in args else 100_000


def cells_of(stem, kind, size):
    """{(arm, quantity, size): value} of one whole process, or none: an
    `ab` table read whole at STEM.out, or the row under STEM.row of a `run`
    the sitting recorded as ended (STEM.ok), its value a cell's median over
    the reps the row holds."""
    if kind == "ab":
        arms, got = parse(stem + ".out")
        if got is None:
            return None
        return {(arms[i], q, size): v[i] for q, v in got.items() for i in (0, 1)}
    if not os.path.exists(stem + ".ok"):
        return None
    rows = glob.glob(os.path.join(stem + ".row", "*", "*.json"))
    if len(rows) != 1:
        return None
    with open(rows[0]) as f:
        row = json.load(f)
    got = {}
    for m in row["measurements"]:
        xs = [x for x in m["samples"] if x is not None]
        if xs:
            # A floor has no rung: its cells are at size 0.
            got[(m["arm"], f"{m['workload']} {m['quantity']}", m.get("size") or 0)] = median(xs)
    return got


def higher_is_better(quantity):
    """The direction of a quantity, or none for one that is no measure of
    the engine: the prime is the host's, and a count is not a rate."""
    workload, q = quantity.split(" ", 1)
    if workload in ("prime", "bound-start"):
        return None
    if q.endswith("_per_s") or "_per_s_" in q:
        return True
    if q.endswith("_us") or q.endswith("_ms"):
        return False
    return None


def median(xs):
    s = sorted(xs)
    n = len(s)
    return (s[(n - 1) // 2] + s[n // 2]) / 2


def interval(xs, conf=0.95):
    """The distribution-free interval of the median: the order statistics
    (k, n+1-k), k the largest with P(Bin(n, 1/2) < k) at most half of
    1 - conf. None where no k reaches it, under six samples at 95%."""
    n = len(xs)
    s = sorted(xs)
    tail = (1 - conf) / 2
    k, cdf = 0, 0.0
    for j in range(n + 1):
        p = math.comb(n, j) / 2**n
        if cdf + p > tail:
            break
        cdf += p
        k = j + 1
    if k < 1:
        return None
    return s[k - 1], s[n - k]


def signed_rank_interval(xs, conf=0.95):
    """The interval of the centre of a symmetric distribution, from the
    signed-rank test inverted over the logs (the Walsh averages' order
    statistics, Hodges and Lehmann), exact for n rounds: (k, N+1-k) of the
    n(n+1)/2 averages, k the largest with P(T < k) at most half of 1 -
    conf under the null. None where no k reaches it."""
    n = len(xs)
    if n == 0:
        return None
    logs = [math.log(x) for x in xs]
    walsh = sorted((logs[i] + logs[j]) / 2 for i in range(n) for j in range(i, n))
    big = n * (n + 1) // 2
    # The null distribution of T, the sum of the ranks with a sign of +.
    counts = [1] + [0] * big
    for r in range(1, n + 1):
        for t in range(big, r - 1, -1):
            counts[t] += counts[t - r]
    total = 2**n
    tail = (1 - conf) / 2
    k, cdf = 0, 0
    for t in range(big + 1):
        if (cdf + counts[t]) / total > tail:
            break
        cdf += counts[t]
        k = t + 1
    if k < 1:
        return None
    return math.exp(walsh[k - 1]), math.exp(walsh[big - k])


ESTIMATORS = {"order": interval, "signed-rank": signed_rank_interval}


def verdict(by_sitting, conf=0.95, estimator="order"):
    """A cell's verdict from its rounds' ratios, a list a sitting: the
    interval over every round of every sitting at `conf`; worse where it
    lies wholly below one and every sitting's median leans below one too;
    within a tenth where it lies above 0.9; unresolved otherwise."""
    pooled = [x for rs in by_sitting for x in rs]
    iv = ESTIMATORS[estimator](pooled, conf)
    if iv is None:
        return "unresolved", None
    if iv[1] < 1.0 and all(median(rs) < 1.0 for rs in by_sitting):
        return "worse", iv
    if iv[0] > TENTH:
        return "within", iv
    return "unresolved", iv


def half_width(iv):
    """The interval's half-width as a fraction: the smallest change the
    rounds could have told from none there."""
    return math.exp((math.log(iv[1]) - math.log(iv[0])) / 2) - 1 if iv else math.inf


def engine(arm):
    """An arm of the engine's, the family the verdict is on; the rest, the
    comparators and the floors, run beside it as its control."""
    return arm.startswith("supdb")


def recorded(out):
    """What a sitting recorded of itself: {first, kind, args}."""
    with open(os.path.join(out, "sitting.txt")) as f:
        lines = dict(l.split(" ", 1) if " " in l else (l, "") for l in f.read().splitlines())
    words = lines.get("process", "").split()
    return {"first": lines.get("first", ""), "kind": words[0] if words else "", "args": words[1:]}


def sitting(out):
    """{(arm, quantity, size): [ratio a round]} of a sitting's whole
    rounds, and the order it ran in."""
    rec = recorded(out)
    size = ab_size(rec["args"]) if rec["kind"] == "ab" else None
    rounds = sorted({int(f.split("-")[0]) for f in os.listdir(out) if re.match(r"^\d+-(base|head)\.(out|ok)$", f)})
    cells = {}
    for r in rounds:
        got = [cells_of(os.path.join(out, f"{r}-{name}"), rec["kind"], size) for name in ("base", "head")]
        if None in got:
            continue
        b, h = got
        for k in sorted(b.keys() & h.keys()):
            up = higher_is_better(k[1])
            if up is None or any(math.isnan(x) for x in (b[k], h[k])) or b[k] <= 0 or h[k] <= 0:
                continue
            cells.setdefault(k, []).append(h[k] / b[k] if up else b[k] / h[k])
    return cells, rec["first"]


def run(base, head, out, first, rounds, sets, process):
    os.makedirs(out, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("SUPDB_") and k not in ("GLIBC_TUNABLES", "MALLOC_ARENA_MAX")}
    for s in sets:
        k, _, v = s.partition("=")
        env[k] = v
    kind, args = process[0], process[1:]
    if kind not in ("ab", "run"):
        print("alternate: a process is `ab ...` or `run ...`", file=sys.stderr)
        return EXIT_ERROR
    size = ab_size(args) if kind == "ab" else None
    order = [("base", base), ("head", head)]
    if first == "head":
        order.reverse()
    with open(os.path.join(out, "sitting.txt"), "w") as f:
        f.write(f"first {first}\nbase {base}\nhead {head}\nset {' '.join(sets)}\nrounds {rounds}\nprocess {' '.join(process)}\n")
    for r in range(1, rounds + 1):
        for name, binary in order:
            stem = os.path.join(out, f"{r}-{name}")
            if cells_of(stem, kind, size) is not None:
                continue
            cmd = [binary, kind] + args
            if kind == "run":
                shutil.rmtree(stem + ".row", ignore_errors=True)
                if os.path.exists(stem + ".ok"):
                    os.remove(stem + ".ok")
                cmd += ["--out", stem + ".row"]
            # The device quiet first: what the process before left to
            # writeback is written now and not in this one's commits, whose
            # tail it was (the second of a round read its load's commit
            # p99 at 0.87x the first's, the head against itself).
            os.sync()
            with open(stem + ".out", "w") as o, open(stem + ".err", "w") as e:
                rc = subprocess.call(cmd, stdout=o, stderr=e, env=env)
            if rc == 0 and kind == "run":
                open(stem + ".ok", "w").close()
            if rc != 0 or cells_of(stem, kind, size) is None:
                print(f"alternate: round {r}, {name}: exit {rc}; see {stem}.err", file=sys.stderr)
                return EXIT_ERROR
        print(f"alternate: round {r} of {rounds}", file=sys.stderr, flush=True)
    return 0


def held_cells(dirs):
    """{cell: [(first, ratios) a sitting]}, or an error's words."""
    sittings = [sitting(d) for d in dirs]
    if not all(c for c, _ in sittings):
        return None, "a sitting holds no whole round"
    held = {}
    for c, first in sittings:
        for k, v in c.items():
            held.setdefault(k, []).append((first, v))
    # Every cell in a sitting of each order: a cell one order alone has
    # read is the order's as much as the change's.
    lone = [k for k, v in held.items() if {f for f, _ in v} != {"base", "head"}]
    if lone:
        return None, f"{len(lone)} cells are not in a sitting of each order, as {lone[0]}"
    return held, None


def read(dirs, estimator="order"):
    held, err = held_cells(dirs)
    if err:
        print(f"alternate: {err}", file=sys.stderr)
        return EXIT_ERROR
    family = [k for k in held if engine(k[0])]
    if not family:
        print("alternate: no cell of an engine arm", file=sys.stderr)
        return EXIT_ERROR
    conf = 1 - ALPHA / len(family)
    rows_out = []
    for k, v in held.items():
        rs = [r for _, r in v]
        verd, iv = verdict(rs, conf, estimator)
        if not engine(k[0]):
            verd = "control " + verd
        rows_out.append((median([x for r in rs for x in r]), k, verd, iv, sum(len(r) for r in rs)))
    rows_out.sort(key=lambda r: (r[0], r[1]))
    print(f"{len(family)} engine cells, each interval at {conf:.7f} (family-wise {ALPHA}, {estimator}); "
          f"{len(held) - len(family)} control cells beside them at the same level")
    print(f"{'arm':<22} {'quantity':<40} {'size':>8} {'median':>8} {'interval':>17} {'half':>7} {'n':>4}  verdict")
    tally = {}
    for med, k, verd, iv, n in rows_out:
        tally[verd] = tally.get(verd, 0) + 1
        ivs = f"[{iv[0]:.3f}, {iv[1]:.3f}]" if iv else "[none]"
        hw = f"{100 * half_width(iv):6.1f}%" if iv else "   none"
        mark = "  WORSE" if verd == "worse" else ""
        print(f"{k[0]:<22} {k[1]:<40} {k[2]:>8} {med:7.3f}x {ivs:>17} {hw:>7} {n:>4}  {verd}{mark}")
    print()
    print(f"{len(family)} engine cells: {tally.get('worse', 0)} worse, {tally.get('within', 0)} within a tenth, "
          f"{tally.get('unresolved', 0)} unresolved, printed and judged by nothing")
    return EXIT_WORSE if tally.get("worse") else 0


def widths(dirs):
    """The half-widths each estimator gives the engine cells, by quantity:
    the count an estimator is chosen by."""
    held, err = held_cells(dirs)
    if err:
        print(f"alternate: {err}", file=sys.stderr)
        return EXIT_ERROR
    family = [k for k in held if engine(k[0])]
    conf = 1 - ALPHA / len(family)

    def kind(q):
        w, name = q.split(" ", 1)
        if "p99" in name or "p50" in name:
            return "latency"
        if w == "scan-lag":
            return "lag"
        if "_3t" in name or "threads" in w or "threaded" in name:
            return "threaded"
        return "rate"

    print(f"{len(family)} engine cells at {conf:.7f}")
    print(f"{'kind':<10} {'cells':>6}  " + "  ".join(f"{e + ' p50/p90/none':>28}" for e in ESTIMATORS))
    for kd in sorted({kind(k[1]) for k in family}) + ["all"]:
        ks = [k for k in family if kd == "all" or kind(k[1]) == kd]
        parts = []
        for e, f in ESTIMATORS.items():
            hs = sorted(half_width(f([x for _, r in held[k] for x in r], conf)) for k in ks)
            fin = [h for h in hs if h != math.inf]
            p = lambda q: f"{100 * fin[int(q * (len(fin) - 1))]:.1f}%" if fin else "-"
            parts.append(f"{p(0.5):>8} {p(0.9):>8} {len(hs) - len(fin):>8}")
        print(f"{kd:<10} {len(ks):>6}  " + "  ".join(f"{x:>28}" for x in parts))
    return 0


def rows(name, dirs):
    merged = None
    for d in dirs:
        rounds = sorted(int(f.split("-")[0]) for f in os.listdir(d) if re.match(rf"^\d+-{name}\.ok$", f))
        if not rounds:
            print(f"alternate: {d} holds no whole round of {name}", file=sys.stderr)
            return EXIT_ERROR
        for r in rounds:
            found = glob.glob(os.path.join(d, f"{r}-{name}.row", "*", "*.json"))
            if len(found) != 1:
                print(f"alternate: round {r} of {d} holds {len(found)} rows", file=sys.stderr)
                return EXIT_ERROR
            with open(found[0]) as f:
                row = json.load(f)
            if merged is None:
                merged, at = row, {}
                for m in merged["measurements"]:
                    at[(m["workload"], m["arm"], m.get("size"), m["quantity"])] = m
                continue
            if row["sha"] != merged["sha"]:
                print(f"alternate: rows of {merged['sha']} and {row['sha']}", file=sys.stderr)
                return EXIT_ERROR
            for k, v in row.items():
                if isinstance(v, list) and k != "measurements":
                    merged[k] = merged.get(k, []) + v
            for m in row["measurements"]:
                key = (m["workload"], m["arm"], m.get("size"), m["quantity"])
                if key in at:
                    at[key]["samples"] += m["samples"]
                else:
                    at[key] = m
                    merged["measurements"].append(m)
    json.dump(merged, sys.stdout, indent=1, ensure_ascii=False)
    print()
    return 0


def self_test():
    import tempfile

    # The interval: none under six at 95%, the extremes at six to eight,
    # and inside the range from nine; at a family's level it needs more.
    assert interval([1, 2, 3, 4, 5]) is None
    assert interval([1, 2, 3, 4, 5, 6]) == (1, 6)
    assert interval(list(range(1, 10))) == (2, 8)
    assert interval(list(range(1, 21))) == (6, 15)
    assert interval(list(range(1, 16)), 1 - ALPHA / 1000) is None
    assert interval(list(range(1, 17)), 1 - ALPHA / 1000) == (1, 16)
    assert higher_is_better("read reads_per_s") is True
    assert higher_is_better("read p99_us") is False
    assert higher_is_better("prime us_per_page") is None
    assert higher_is_better("load device_bytes_per_byte") is None
    # The signed-rank interval: none at five rounds at 95%, the extremes at
    # six, and the centre of a symmetric sample inside it.
    assert signed_rank_interval([math.exp(i) for i in range(1, 6)]) is None
    lo, hi = signed_rank_interval([math.exp(i) for i in range(1, 7)])
    assert abs(lo - math.e) < 1e-9 and abs(hi - math.exp(6)) < 1e-9
    lo, hi = signed_rank_interval([math.exp(i) for i in range(1, 21)])
    assert math.exp(5) < lo < math.exp(10.5) < hi < math.exp(16)
    assert signed_rank_interval([1.0] * 17, 1 - ALPHA / 1000) == (1.0, 1.0)
    # The verdicts at their edges, over every round of both sittings.
    up = [0.97, 0.98, 0.99, 1.01, 1.02, 1.03]
    down = [0.80, 0.82, 0.85, 0.86, 0.88, 0.89]
    assert verdict([up, up])[0] == "within"
    assert verdict([down, down])[0] == "worse"
    assert verdict([down, down], estimator="signed-rank")[0] == "worse"
    # Worse at any size the interval clears, not only past a tenth.
    assert verdict([[0.97] * 6, [0.98] * 6])[0] == "worse"
    assert verdict([[0.80, 0.85, 0.97, 1.02, 1.05, 1.10]] * 2)[0] == "unresolved"
    assert verdict([[0.95, 0.99]])[0] == "unresolved"
    # A sitting that leans the other way is no worse, whatever the pool.
    assert verdict([[0.8] * 20, [1.0, 1.0, 1.0, 1.01, 1.01, 1.01]])[0] == "unresolved"
    assert half_width((0.9, 1.0 / 0.9)) - 1 / 0.9 + 1 < 1e-9
    assert ab_size(["--arms", "a,b", "--size", "30000"]) == 30000
    tbl = lambda a, b: (
        "quantity      supdb   lmdb   B/A B above A sign p\n"
        f"read reads_per_s    {a:.4f}   {b:.4f}   1.0x 0/1 1.000\n"
        f"read p99_us    {1e6 / a:.4f}   {1e6 / b:.4f}   1.0x 0/1 1.000\n\n"
        "2 quantities: 0 marked *\n"
    )

    def sittings(slow, jit, rounds=12, orders=("base", "head"), control=1.0):
        dirs = []
        for first in orders:
            d = tempfile.mkdtemp()
            open(os.path.join(d, "sitting.txt"), "w").write(f"first {first}\nprocess ab --size 10000\n")
            for r in range(1, rounds + 1):
                j = 1 + jit * ((r * 7) % 5 - 2)
                open(os.path.join(d, f"{r}-base.out"), "w").write(tbl(1000, 500))
                open(os.path.join(d, f"{r}-head.out"), "w").write(tbl(1000 * j * slow, 500 * j * control))
            dirs.append(d)
        return dirs

    def quiet(f, *a):
        old, sys.stdout = sys.stdout, open(os.devnull, "w")
        olde, sys.stderr = sys.stderr, open(os.devnull, "w")
        try:
            return f(*a)
        finally:
            sys.stdout, sys.stderr = old, olde

    # A head made slower by hand is worse, by either estimator, a twentieth
    # as well as a sixth; the head against itself passes; a head as fast
    # with a spread past a tenth is unresolved, printed and judged by
    # nothing.
    assert quiet(read, sittings(0.85, 0.01)) == EXIT_WORSE
    assert quiet(read, sittings(0.85, 0.01), "signed-rank") == EXIT_WORSE
    assert quiet(read, sittings(1.0, 0.01)) == 0
    assert quiet(read, sittings(0.95, 0.05)) == EXIT_WORSE
    assert quiet(read, sittings(1.0, 0.1)) == 0
    held, _ = held_cells(sittings(1.0, 0.1))
    assert verdict([r for _, r in held[("supdb", "read reads_per_s", 10000)]], 1 - ALPHA / 2)[0] == "unresolved"
    # The comparators are the control and not the family: a control slower
    # by hand is printed and fails nothing.
    assert quiet(read, sittings(1.0, 0.0, control=0.8)) == 0
    import io
    old, sys.stdout = sys.stdout, io.StringIO()
    try:
        read(sittings(1.0, 0.01))
        said = sys.stdout.getvalue()
    finally:
        sys.stdout = old
    assert said.startswith(f"2 engine cells, each interval at {1 - ALPHA / 2:.7f}"), said
    assert "control within" in said
    old, sys.stdout = sys.stdout, io.StringIO()
    try:
        read(sittings(1.0, 0.01), "signed-rank")
        said = sys.stdout.getvalue()
    finally:
        sys.stdout = old
    assert "(family-wise 0.05, signed-rank)" in said, said
    # The two estimators differ where the rounds are skewed.
    skew = [0.90, 0.97, 0.98, 0.985, 0.99, 0.995, 1.0, 1.005, 1.01, 1.02, 1.03, 1.2]
    assert interval(skew) != signed_rank_interval(skew)
    assert verdict([skew[:6], skew[6:]], estimator="signed-rank")[1] == signed_rank_interval(skew)
    assert verdict([skew[:6], skew[6:]])[1] == interval(skew)
    # The family's size sets the level: eight rounds over both sittings
    # give a cell of four an interval and a cell of eight none.
    held, _ = held_cells(sittings(1.0, 0.0, rounds=4))
    cell = [r for _, r in held[("supdb", "read reads_per_s", 10000)]]
    assert verdict(cell, 1 - ALPHA / 4)[1] is not None
    assert verdict(cell, 1 - ALPHA / 8)[1] is None
    # A read with no engine arm's cell has no family, and no verdict.
    only = tempfile.mkdtemp()
    for first in ("base", "head"):
        d = os.path.join(only, first)
        os.makedirs(d)
        open(os.path.join(d, "sitting.txt"), "w").write(f"first {first}\nprocess ab --size 10000\n")
        for r in range(1, 7):
            for name in ("base", "head"):
                open(os.path.join(d, f"{r}-{name}.out"), "w").write(tbl(1000, 500).replace("supdb", "lmdbx"))
    assert quiet(read, [os.path.join(only, f) for f in ("base", "head")]) == EXIT_ERROR
    assert quiet(widths, sittings(1.0, 0.01)) == 0
    # A read of one sitting, or of two in one order, is no verdict.
    assert quiet(read, sittings(1.0, 0.01)[:1]) == EXIT_ERROR
    assert quiet(read, sittings(1.0, 0.01, orders=("base", "base"))) == EXIT_ERROR
    # A sitting with no whole round is no verdict.
    d = tempfile.mkdtemp()
    open(os.path.join(d, "sitting.txt"), "w").write("first head\nprocess ab\n")
    open(os.path.join(d, "1-base.out"), "w").write("quantity a b\n")
    assert quiet(read, [sittings(1.0, 0.01)[0], d]) == EXIT_ERROR
    e = tempfile.mkdtemp()
    open(os.path.join(e, "sitting.txt"), "w").write("first base\nprocess ab\n")
    assert quiet(read, [e, d]) == EXIT_ERROR

    # `run` runs the rounds it was given and no fewer, though every cell
    # resolved before the last: a stand-in for the binaries prints a table
    # whose rate is its argument's.
    work = tempfile.mkdtemp()
    stub = os.path.join(work, "stub.sh")
    open(stub, "w").write(
        "#!/bin/sh\n"
        'v=$(cat "$0.$STUB_WHO") || exit 1\n'
        "printf 'quantity  supdb  lmdb  B/A\\nread reads_per_s  %s  500  1.0x\\n\\n1 quantities: 0 marked *\\n' \"$v\"\n"
    )
    os.chmod(stub, 0o755)
    open(stub + ".x", "w").write("1000\n")
    os.environ["STUB_WHO"] = "x"
    out = tempfile.mkdtemp()
    assert quiet(run, stub, stub, out, "base", 9, [], ["ab"]) == 0
    assert len([f for f in os.listdir(out) if f.endswith("-head.out")]) == 9
    # A round already whole is kept: a sitting taken up again runs only
    # what it lacks.
    os.remove(os.path.join(out, "9-head.out"))
    stamp = os.path.getmtime(os.path.join(out, "8-head.out"))
    assert quiet(run, stub, stub, out, "base", 9, [], ["ab"]) == 0
    assert os.path.getmtime(os.path.join(out, "8-head.out")) == stamp
    assert os.path.exists(os.path.join(out, "9-head.out"))
    # A --set reaches both processes: here it names the rate file both
    # read, the one the environment names being gone, so without it the
    # sitting fails and with it both read one rate.
    os.remove(stub + ".x")
    open(stub + ".slow", "w").write("950\n")
    assert quiet(run, stub, stub, tempfile.mkdtemp(), "base", 3, [], ["ab"]) == EXIT_ERROR
    assert quiet(run, stub, stub, tempfile.mkdtemp(), "base", 3, ["STUB_WHO=slow"], ["ab"]) == 0
    del os.environ["STUB_WHO"]

    # A `run` process: a row of the series under --out, read whole only
    # once the process ended well, its cells by arm, quantity and size.
    rowstub = os.path.join(work, "row.sh")
    open(rowstub, "w").write(
        "#!/bin/sh\n"
        'out=""; while [ $# -gt 0 ]; do [ "$1" = --out ] && out=$2; shift; done\n'
        'mkdir -p "$out/quick" || exit 1\n'
        'r=$(cat "$0.rate")\n'
        'printf \'{"sha": "abc", "cold_refused": ["c"], "measurements": [\'"\n"\'{"workload": "read", "arm": "supdb", "size": 10000, "quantity": "reads_per_s", "samples": [%s]},\'"\n"\'{"workload": "read", "arm": "lmdb", "size": 30000, "quantity": "p99_us", "samples": [3.0, 5.0, 4.0]},\'"\n"\'{"workload": "load", "arm": "supdb", "size": 10000, "quantity": "device_bytes_per_byte", "samples": [2.0]},\'"\n"\'{"workload": "mem-floor", "arm": "floor", "size": null, "quantity": "ops_per_s", "samples": [9.0]}]}\' "$r" > "$out/quick/row.json"\n'
        '[ "$(cat "$0.fail" 2>/dev/null)" = 1 ] && exit 1\n'
        "exit 0\n"
    )
    os.chmod(rowstub, 0o755)
    open(rowstub + ".rate", "w").write("1000\n")
    dirs = []
    for first in ("base", "head"):
        d = tempfile.mkdtemp()
        assert quiet(run, rowstub, rowstub, d, first, 8, [], ["run", "--scale", "quick", "--reps", "1"]) == 0
        dirs.append(d)
    got = cells_of(os.path.join(dirs[0], "1-head"), "run", None)
    assert got == {
        ("supdb", "read reads_per_s", 10000): 1000.0,
        ("lmdb", "read p99_us", 30000): 4.0,
        ("supdb", "load device_bytes_per_byte", 10000): 2.0,
        ("floor", "mem-floor ops_per_s", 0): 9.0,
    }, got
    assert sorted(sitting(dirs[0])[0]) == [
        ("floor", "mem-floor ops_per_s", 0),
        ("lmdb", "read p99_us", 30000),
        ("supdb", "read reads_per_s", 10000),
    ]
    assert quiet(read, dirs) == 0
    # One build's rows as one row: a cell's samples the rounds', both
    # sittings', in order, and a cell one process alone had kept.
    import io
    old, sys.stdout = sys.stdout, io.StringIO()
    try:
        assert rows("head", dirs) == 0
        merged = json.loads(sys.stdout.getvalue())
    finally:
        sys.stdout = old
    by = {(m["arm"], m["quantity"]): m["samples"] for m in merged["measurements"]}
    assert by[("supdb", "reads_per_s")] == [1000.0] * 16, by
    assert by[("lmdb", "p99_us")] == [3.0, 5.0, 4.0] * 16
    assert len(merged["measurements"]) == 4
    assert merged["cold_refused"] == ["c"] * 16
    assert quiet(rows, "head", [tempfile.mkdtemp()]) == EXIT_ERROR
    other = glob.glob(os.path.join(dirs[1], "3-head.row", "*", "*.json"))[0]
    text = open(other).read().replace('"abc"', '"abd"')
    open(other, "w").write(text)
    assert quiet(rows, "head", dirs) == EXIT_ERROR
    # A process that wrote its row and failed is no round.
    open(rowstub + ".fail", "w").write("1\n")
    d = tempfile.mkdtemp()
    assert quiet(run, rowstub, rowstub, d, "base", 2, [], ["run"]) == EXIT_ERROR
    assert cells_of(os.path.join(d, "1-base"), "run", None) is None
    assert quiet(run, rowstub, rowstub, d, "base", 2, [], ["bench"]) == EXIT_ERROR
    print("alternate self-test: ok")
    return 0


def main(argv):
    if argv[1:2] == ["--self-test"]:
        return self_test()
    if argv[1:2] == ["read"] and len(argv) >= 3:
        rest = argv[2:]
        est = "order"
        if rest[:1] == ["--estimator"] and len(rest) > 2 and rest[1] in ESTIMATORS:
            est, rest = rest[1], rest[2:]
        return read(rest, est)
    if argv[1:2] == ["widths"] and len(argv) >= 3:
        return widths(argv[2:])
    if argv[1:2] == ["rows"] and len(argv) >= 4 and argv[2] in ("base", "head"):
        return rows(argv[2], argv[3:])
    if argv[1:2] == ["run"] and "--" in argv:
        cut = argv.index("--")
        head, process = argv[2:cut], argv[cut + 1 :]
        if len(head) < 3 or not process:
            print(__doc__, file=sys.stderr)
            return EXIT_ERROR
        base, headbin, out = head[:3]
        rest = head[3:]
        opt = lambda name, d: rest[rest.index(name) + 1] if name in rest else d
        first = opt("--first", "base")
        if first not in ("base", "head"):
            print("--first takes base or head", file=sys.stderr)
            return EXIT_ERROR
        sets = [rest[i + 1] for i, a in enumerate(rest) if a == "--set"]
        return run(base, headbin, out, first, int(opt("--rounds", "12")), sets, process)
    print(__doc__, file=sys.stderr)
    return EXIT_ERROR


if __name__ == "__main__":
    sys.exit(main(sys.argv))
