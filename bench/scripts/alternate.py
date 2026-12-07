#!/usr/bin/env python3
"""alternate.py: two builds of the suite priced against each other, a
process at a time. The pairing gate's one implementation
(`scripts/check.sh pair`, through `bench/scripts/pair-gate.sh`).

    alternate.py run BASE_BIN HEAD_BIN OUT [--first base|head]
                     [--min-rounds N] [--max-rounds N] [--set VAR=VALUE ...]
                     -- AB_ARGS...
    alternate.py read OUT1 [OUT2 ...]
    alternate.py --self-test

`run` is one sitting: rounds of one process of each binary, `BIN ab
AB_ARGS`, the binary --first names first in every round, until every cell
is resolved (`verdict`) after at least --min-rounds (6), or --max-rounds
(100) are run. Each process's table goes to OUT/<round>-<base|head>.out, and a round
whose two tables are already whole is kept, so a sitting cut by a restart
is taken up where it stopped. Every process starts on a quiet device: the
filesystems are synced before it, so what the one before it left to
writeback is not in its commits. Every SUPDB_ variable and glibc's two
tunables are scrubbed from both processes' environments, as `pair.sh`
scrubs them, and each --set is given to both, so an option the suite reads
from the environment is the same in both arms. Its exit is 0 when every
cell resolved, 3 when the cap came first, 2 when a process failed.

`read` reads one sitting or several, by default two with the order
flipped. For every quantity of every arm the two builds' tables carry
whose direction is known, a cell's ratio is head's over base's in the
direction the quantity is good (above one: head is better), taken a round
at a time, and its interval is the order statistics' interval of those
ratios' median at 95% (`interval`), with no bootstrap: under six rounds
there is none. A sitting's verdict on a cell:

    within a tenth   the interval lies above 0.9;
    worse            the interval lies below one and the median is 0.9
                     or less: slower, by a tenth or more;
    unresolved       anything else: the rounds cannot tell, including a
                     cell slower by less than a tenth whose interval still
                     reaches 0.9.

Across sittings a cell is within a tenth or worse only where every
sitting says so, and unresolved otherwise. The exit is 1 where any cell
is worse, else 3 where any is unresolved, else 0; 2 where a sitting
could not be read. Every cell is of the change, the comparators' included:
the cells the change cannot reach are the pairing's control (CLAUDE.md).
"""
import math
import os
import re
import subprocess
import sys

ROW = re.compile(r"^(\S+ \S+)\s+(-?[\d.]+|NaN|nan)\s+(-?[\d.]+|NaN|nan)\s+")
TENTH = 0.9
EXIT_WORSE, EXIT_ERROR, EXIT_UNRESOLVED = 1, 2, 3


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


def verdict(ratios):
    """A sitting's verdict on a cell from its rounds' ratios."""
    iv = interval(ratios)
    if iv is None:
        return "unresolved", None
    if iv[0] > TENTH:
        return "within", iv
    if iv[1] < 1.0 and median(ratios) <= TENTH:
        return "worse", iv
    return "unresolved", iv


def sitting(out):
    """{(arm, quantity): [ratio a round]} of a sitting's whole rounds."""
    rounds = sorted({int(f.split("-")[0]) for f in os.listdir(out) if re.match(r"^\d+-(base|head)\.out$", f)})
    cells = {}
    for r in rounds:
        tables = {}
        for name in ("base", "head"):
            arms, got = parse(os.path.join(out, f"{r}-{name}.out"))
            if got is None:
                break
            tables[name] = (arms, got)
        if len(tables) < 2:
            continue
        (ba, bg), (ha, hg) = tables["base"], tables["head"]
        for q in sorted(bg.keys() & hg.keys()):
            up = higher_is_better(q)
            if up is None:
                continue
            for i in (0, 1):
                if ba[i] != ha[i]:
                    continue
                b, h = bg[q][i], hg[q][i]
                if any(math.isnan(x) for x in (b, h)) or b <= 0 or h <= 0:
                    continue
                cells.setdefault((ba[i], q), []).append(h / b if up else b / h)
    return cells


def run(base, head, out, first, min_rounds, max_rounds, sets, ab_args):
    os.makedirs(out, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("SUPDB_") and k not in ("GLIBC_TUNABLES", "MALLOC_ARENA_MAX")}
    for s in sets:
        k, _, v = s.partition("=")
        env[k] = v
    order = [("base", base), ("head", head)]
    if first == "head":
        order.reverse()
    with open(os.path.join(out, "sitting.txt"), "w") as f:
        f.write(f"first {first}\nbase {base}\nhead {head}\nset {' '.join(sets)}\nab {' '.join(ab_args)}\n")
    for r in range(1, max_rounds + 1):
        for name, binary in order:
            path = os.path.join(out, f"{r}-{name}.out")
            if parse(path)[1] is not None:
                continue
            # The device quiet first: what the process before left to
            # writeback is written now and not in this one's commits, whose
            # tail it was (the second of a round read its load's commit
            # p99 at 0.87x the first's, the head against itself).
            os.sync()
            with open(path, "w") as o, open(path[:-4] + ".err", "w") as e:
                rc = subprocess.call([binary, "ab"] + ab_args, stdout=o, stderr=e, env=env)
            if rc != 0 or parse(path)[1] is None:
                print(f"alternate: round {r}, {name}: exit {rc}; see {path[:-4]}.err", file=sys.stderr)
                return EXIT_ERROR
        if r >= min_rounds:
            cells = sitting(out)
            open_cells = [k for k, v in cells.items() if verdict(v)[0] == "unresolved"]
            print(f"alternate: round {r}: {len(cells) - len(open_cells)} of {len(cells)} cells resolved", file=sys.stderr, flush=True)
            if cells and not open_cells:
                return 0
        else:
            print(f"alternate: round {r} of at least {min_rounds}", file=sys.stderr, flush=True)
    return EXIT_UNRESOLVED


def read(dirs):
    sittings = [sitting(d) for d in dirs]
    if not all(sittings):
        print("alternate: a sitting holds no whole round", file=sys.stderr)
        return EXIT_ERROR
    keys = sorted(set.intersection(*(set(s) for s in sittings)))
    tally = {"within": 0, "worse": 0, "unresolved": 0}
    print(f"{'arm':<22} {'quantity':<40} " + "  ".join(f"{'sitting ' + str(i + 1):>38}" for i in range(len(sittings))) + "  verdict")
    for k in keys:
        parts, vs = [], []
        for s in sittings:
            v, iv = verdict(s[k])
            vs.append(v)
            ivs = f"[{iv[0]:.3f}, {iv[1]:.3f}]" if iv else "[none: n<6]"
            parts.append(f"{median(s[k]):7.3f}x {ivs:>17} n={len(s[k]):<3}")
        final = vs[0] if all(v == vs[0] for v in vs) and vs[0] != "unresolved" else "unresolved"
        tally[final] += 1
        mark = {"within": "", "worse": "  WORSE BY A TENTH", "unresolved": "  UNRESOLVED"}[final]
        print(f"{k[0]:<22} {k[1]:<40} " + "  ".join(f"{p:>38}" for p in parts) + f"  {final}{mark}")
    print(f"\n{len(keys)} cells: {tally['within']} within a tenth, {tally['worse']} worse by a tenth or more, {tally['unresolved']} unresolved")
    if tally["worse"]:
        return EXIT_WORSE
    if tally["unresolved"]:
        return EXIT_UNRESOLVED
    return 0


def self_test():
    import tempfile

    # The interval: none under six at 95%, the extremes at six to eight,
    # and inside the range from nine.
    assert interval([1, 2, 3, 4, 5]) is None
    assert interval([1, 2, 3, 4, 5, 6]) == (1, 6)
    assert interval(list(range(1, 10))) == (2, 8)
    assert interval(list(range(1, 21))) == (6, 15)
    assert higher_is_better("read reads_per_s") is True
    assert higher_is_better("read p99_us") is False
    assert higher_is_better("prime us_per_page") is None
    assert higher_is_better("load device_bytes_per_byte") is None
    # The verdicts at their edges.
    assert verdict([0.95, 0.96, 0.97, 0.98, 0.99, 1.0])[0] == "within"
    assert verdict([0.80, 0.82, 0.85, 0.86, 0.88, 0.89])[0] == "worse"
    assert verdict([0.80, 0.85, 0.92, 0.95, 0.97, 0.99])[0] == "unresolved"
    assert verdict([0.88, 0.89, 0.91, 0.93, 0.95, 0.99])[0] == "unresolved"
    assert verdict([0.95, 0.99])[0] == "unresolved"
    tbl = lambda a, b: (
        "quantity      supdb   lmdb   B/A B above A sign p\n"
        f"read reads_per_s    {a:.4f}   {b:.4f}   1.0x 0/1 1.000\n"
        f"read p99_us    {1e6 / a:.4f}   {1e6 / b:.4f}   1.0x 0/1 1.000\n\n"
        "2 quantities: 0 marked *\n"
    )

    def sittings(slow, jit, rounds=8):
        dirs = []
        for _ in range(2):
            d = tempfile.mkdtemp()
            for r in range(1, rounds + 1):
                j = 1 + jit * ((r * 7) % 5 - 2)
                open(os.path.join(d, f"{r}-base.out"), "w").write(tbl(1000, 500))
                open(os.path.join(d, f"{r}-head.out"), "w").write(tbl(1000 * j * slow, 500 * j))
            dirs.append(d)
        return dirs

    def quiet(f, *a):
        old, sys.stdout = sys.stdout, open(os.devnull, "w")
        olde, sys.stderr = sys.stderr, open(os.devnull, "w")
        try:
            return f(*a)
        finally:
            sys.stdout, sys.stderr = old, olde

    # A head made a tenth slower by hand is worse; the head against itself
    # is within; one a twentieth slower with a wide spread is unresolved.
    assert quiet(read, sittings(0.85, 0.01)) == EXIT_WORSE
    assert quiet(read, sittings(1.0, 0.01)) == 0
    assert quiet(read, sittings(0.95, 0.05)) == EXIT_UNRESOLVED
    # Too few rounds is unresolved, never within.
    assert quiet(read, sittings(1.0, 0.0, rounds=4)) == EXIT_UNRESOLVED
    # A sitting with no whole round is no verdict.
    d = tempfile.mkdtemp()
    open(os.path.join(d, "1-base.out"), "w").write("quantity a b\n")
    assert quiet(read, [d]) == EXIT_ERROR
    # `run` stops once every cell resolves, and runs to the cap where
    # none does: a stand-in for the binaries prints a table whose rate is
    # its argument's.
    stub = os.path.join(tempfile.mkdtemp(), "stub.sh")
    open(stub, "w").write(
        "#!/bin/sh\n"
        'v=$(cat "$0.$STUB_WHO") || exit 1\n'
        "printf 'quantity  supdb  lmdb  B/A\\nread reads_per_s  %s  500  1.0x\\n\\n1 quantities: 0 marked *\\n' \"$v\"\n"
    )
    os.chmod(stub, 0o755)
    base, head = stub, stub
    out = tempfile.mkdtemp()
    open(stub + ".x", "w").write("1000\n")
    os.environ["STUB_WHO"] = "x"
    assert quiet(run, base, head, out, "base", 6, 20, [], []) == 0
    assert len([f for f in os.listdir(out) if f.endswith("-head.out")]) == 6
    # A --set reaches both processes: here it names the rate file both
    # read, the one the environment names being gone, so without it the
    # sitting fails and with it both read one rate and resolve within.
    os.remove(stub + ".x")
    open(stub + ".slow", "w").write("950\n")
    assert quiet(run, base, head, tempfile.mkdtemp(), "base", 6, 9, [], []) == EXIT_ERROR
    out = tempfile.mkdtemp()
    assert quiet(run, base, head, out, "base", 6, 9, ["STUB_WHO=slow"], []) == 0
    # A head whose rate swings between a tenth over and a tenth under
    # never resolves: the sitting runs to its cap and says so.
    swing = os.path.join(os.path.dirname(stub), "swing.sh")
    open(swing, "w").write(
        "#!/bin/sh\n"
        'n=$(cat "$0.n" 2>/dev/null || echo 0); echo $((n + 1)) > "$0.n"\n'
        "v=$((950 + (n % 2) * 100 - (n % 3) * 50))\n"
        "printf 'quantity  supdb  lmdb  B/A\\nread reads_per_s  %s  500  1.0x\\n\\n1 quantities: 0 marked *\\n' \"$v\"\n"
    )
    os.chmod(swing, 0o755)
    out = tempfile.mkdtemp()
    assert quiet(run, base, swing, out, "base", 6, 9, ["STUB_WHO=slow"], []) == EXIT_UNRESOLVED
    assert len([f for f in os.listdir(out) if f.endswith("-head.out")]) == 9
    del os.environ["STUB_WHO"]
    print("alternate self-test: ok")
    return 0


def main(argv):
    if argv[1:2] == ["--self-test"]:
        return self_test()
    if argv[1:2] == ["read"] and len(argv) >= 3:
        return read(argv[2:])
    if argv[1:2] == ["run"] and "--" in argv:
        cut = argv.index("--")
        head, ab_args = argv[2:cut], argv[cut + 1 :]
        if len(head) < 3:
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
        return run(base, headbin, out, first, int(opt("--min-rounds", "6")), int(opt("--max-rounds", "100")), sets, ab_args)
    print(__doc__, file=sys.stderr)
    return EXIT_ERROR


if __name__ == "__main__":
    sys.exit(main(sys.argv))
