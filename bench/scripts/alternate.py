#!/usr/bin/env python3
"""alternate.py: two builds of the suite priced against each other, a
process at a time.

    alternate.py run BASE_BIN HEAD_BIN OUT --rounds N --first base|head -- AB_ARGS...
    alternate.py read OUT1 [OUT2]
    alternate.py --self-test

`run` is one sitting: N rounds, each round one process of each binary,
`BIN ab AB_ARGS`, the binary named by --first first in every round. Each
process's table goes to OUT/<round>-<base|head>.out, and a round whose
two tables are already whole is kept, so a sitting cut by a restart is
taken up where it stopped. Every SUPDB_ variable is scrubbed from both
processes' environments, as `pair.sh` scrubs them. Run it on an otherwise
idle machine.

`read` reads one sitting, or two with the order flipped: for every
quantity of every arm both binaries' tables carry, the median of each
binary's samples, the ratio of head's median to base's in the direction
the quantity is good (above one: head is better), and the interval of the
rounds' paired ratios that the order statistics give for their median at
95% (`interval`), which is no bootstrap: with fewer than six rounds there
is none, and the cell says so. A cell is worse by a tenth where its ratio
is under 0.9; read over two sittings, a cell worse by a tenth in both is
the verdict's, and the exit is 1 where any is, 0 where none, 2 where a
sitting could not be read. The comparison is of two binaries, so every
cell is of the change, the comparators' included: a cell the change
cannot reach is the control, and its lean is what the reach's must
exceed (CLAUDE.md, a pairing's control).
"""
import math
import os
import re
import subprocess
import sys

ROW = re.compile(r"^(\S+ \S+)\s+(-?[\d.]+|NaN|nan)\s+(-?[\d.]+|NaN|nan)\s+")


def parse(path):
    """An `ab` table: {quantity: (a, b)} and the arms' names."""
    with open(path) as f:
        lines = f.read().splitlines()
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
    """The direction of a quantity, None where it is no measure of the
    engine (the prime is the host's)."""
    q = quantity.split()[1]
    if quantity.startswith("prime "):
        return None
    if q.endswith("_per_s") or "_per_s_" in q or q in ("appended_per_record", "sst_levels", "sst_files_below_l0", "room_above_bytes"):
        return True
    if q.endswith("_us") or q.endswith("_ms") or q.endswith("_per_byte") or q.endswith("_bytes") or q == "unrecovered_batches":
        return False
    # A count per operation, under a bound: a cost.
    return False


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


def run(base, head, out, rounds, first, ab_args):
    os.makedirs(out, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("SUPDB_") and k not in ("GLIBC_TUNABLES", "MALLOC_ARENA_MAX")}
    order = [("base", base), ("head", head)]
    if first == "head":
        order.reverse()
    with open(os.path.join(out, "sitting.txt"), "w") as f:
        f.write(f"first {first}\nbase {base}\nhead {head}\nab {' '.join(ab_args)}\n")
    for r in range(1, rounds + 1):
        for name, binary in order:
            path = os.path.join(out, f"{r}-{name}.out")
            if parse(path)[1] is not None:
                continue
            with open(path, "w") as o, open(path[:-4] + ".err", "w") as e:
                rc = subprocess.call([binary, "ab"] + ab_args, stdout=o, stderr=e, env=env)
            if rc != 0 or parse(path)[1] is None:
                print(f"alternate: round {r}, {name}: exit {rc}; see {path[:-4]}.err", file=sys.stderr)
                return 1
        print(f"alternate: round {r} of {rounds} done", file=sys.stderr, flush=True)
    return 0


def sitting(out):
    """{(arm, quantity): {"base": [..], "head": [..], "pairs": [..]}} of a sitting."""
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
        for q in bg.keys() & hg.keys():
            for i in (0, 1):
                if ba[i] != ha[i]:
                    continue
                b, h = bg[q][i], hg[q][i]
                if any(math.isnan(x) for x in (b, h)):
                    continue
                c = cells.setdefault((ba[i], q), {"base": [], "head": [], "pairs": []})
                c["base"].append(b)
                c["head"].append(h)
                up = higher_is_better(q)
                if up is not None and b > 0 and h > 0:
                    c["pairs"].append(h / b if up else b / h)
    return cells


def verdicts(cells):
    out = {}
    for key, c in cells.items():
        up = higher_is_better(key[1])
        if up is None or not c["pairs"]:
            continue
        mb, mh = median(c["base"]), median(c["head"])
        if mb <= 0 or mh <= 0:
            continue
        ratio = mh / mb if up else mb / mh
        out[key] = (ratio, interval(c["pairs"]), len(c["pairs"]))
    return out


def read(dirs):
    vs = [verdicts(sitting(d)) for d in dirs]
    if not all(vs):
        print("alternate: a sitting holds no whole round", file=sys.stderr)
        return 2
    keys = sorted(set.intersection(*(set(v) for v in vs)))
    worse = []
    print(f"{'arm':<22} {'quantity':<40} " + "  ".join(f"{'sitting ' + str(i + 1):>26}" for i in range(len(vs))))
    for k in keys:
        parts = []
        for v in vs:
            ratio, iv, n = v[k]
            ivs = f"[{iv[0]:.3f}, {iv[1]:.3f}]" if iv else "[none: n<6]"
            parts.append(f"{ratio:7.3f}x {ivs:>17}")
        mark = ""
        if all(v[k][0] < 0.9 for v in vs):
            worse.append(k)
            mark = "  WORSE BY A TENTH"
        print(f"{k[0]:<22} {k[1]:<40} " + "  ".join(f"{p:>26}" for p in parts) + mark)
    print(f"\n{len(keys)} cells; {len(worse)} worse by more than a tenth in every sitting read")
    return 1 if worse else 0


def self_test():
    # The interval: none under six at 95%, the extremes at six to eight,
    # and inside the range from nine.
    assert interval([1, 2, 3, 4, 5]) is None
    assert interval([1, 2, 3, 4, 5, 6]) == (1, 6)
    assert interval(list(range(1, 10))) == (2, 8)
    assert interval(list(range(1, 21))) == (6, 15)
    assert higher_is_better("read reads_per_s") is True
    assert higher_is_better("read p99_us") is False
    assert higher_is_better("prime us_per_page") is None
    # Two sittings over a table made a tenth slower by hand fail; the same
    # tables against themselves pass.
    import tempfile
    tbl = lambda a, b: (
        "quantity      supdb   lmdb   B/A B above A sign p\n"
        f"read reads_per_s    {a:.4f}   {b:.4f}   1.0x 0/1 1.000\n"
        f"read p99_us    {1e6 / a:.4f}   {1e6 / b:.4f}   1.0x 0/1 1.000\n\n"
        "2 quantities: 0 marked *\n"
    )
    for slow, want in ((0.88, 1), (1.0, 0)):
        dirs = []
        for _ in range(2):
            d = tempfile.mkdtemp()
            for r in range(1, 9):
                jitter = 1 + 0.01 * ((r * 7) % 5 - 2)
                open(os.path.join(d, f"{r}-base.out"), "w").write(tbl(1000 * jitter, 500))
                open(os.path.join(d, f"{r}-head.out"), "w").write(tbl(1000 * jitter * slow, 500))
            dirs.append(d)
        devnull = open(os.devnull, "w")
        old, sys.stdout = sys.stdout, devnull
        try:
            got = read(dirs)
        finally:
            sys.stdout = old
        assert got == want, (slow, got)
    # A sitting with no whole round is no verdict.
    d = tempfile.mkdtemp()
    open(os.path.join(d, "1-base.out"), "w").write("quantity a b\n")
    old, sys.stderr = sys.stderr, open(os.devnull, "w")
    try:
        assert read([d]) == 2
    finally:
        sys.stderr = old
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
            return 2
        base, headbin, out = head[:3]
        rest = head[3:]
        rounds = int(rest[rest.index("--rounds") + 1]) if "--rounds" in rest else 8
        first = rest[rest.index("--first") + 1] if "--first" in rest else "base"
        if first not in ("base", "head"):
            print("--first takes base or head", file=sys.stderr)
            return 2
        return run(base, headbin, out, rounds, first, ab_args)
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
