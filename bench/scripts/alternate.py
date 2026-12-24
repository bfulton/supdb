#!/usr/bin/env python3
"""alternate.py: two builds of the suite priced against each other, a
process at a time. The pairing gate's one implementation
(`scripts/check.sh pair`, through `bench/scripts/pair-gate.sh`).

    alternate.py run BASE_BIN HEAD_BIN OUT [--first base|head]
                     [--rounds N] [--plan FILE] [--set VAR=VALUE ...]
                     [--head-args "ARGS"] -- ab|run ARGS...
    alternate.py read --suites same|differ [--removed FILE] [--itself | --control]
                      OUT1 OUT2 [...]
    alternate.py widths OUT1 OUT2 [...]
    alternate.py rows base|head OUTDIR OUT1 [...]
    alternate.py least ROWDIR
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
--head-args are arguments the head's processes take after ARGS and the
base's do not, for what a base cannot be asked (`bench run --without`, the
row less the passes the base does not name); the sitting records them.
Its exit is 0 when every round ran, 2 when a process failed.

`read` reads sittings, at least two, with the order flipped between them.
A cell is an arm, a quantity whose direction is known, and a size; its
ratio is head's over base's in the direction the quantity is good (above
one: head is better), taken a round at a time, and its interval is taken
over every round of every sitting: the signed-rank interval of the centre
of the logs (`signed_rank_interval`), whose premise, a distribution
symmetric about its centre, the two sittings make under the null: the
second is the first with the order flipped, so a round's log ratio in one
is the mirror of the other's. Paired head against itself at the quick
gate's shape, it gave the engine's cells half-widths a fifth to a third
narrower than the order statistics' interval of the median (`widths`).
The family is the engine arms' cells, and each interval is at 1 - 0.05/m
for its m cells, so a pairing of two builds that differ in nothing calls
one of them worse at most one time in twenty; the comparators and the
floors run in the same rounds as the control and are printed at the same
level. A cell is

    worse            its interval lies wholly below one, and the median of
                     every sitting leans below one too;
    better           its interval lies wholly above 1/0.9, every sitting
                     leaning above one: better by more than a tenth, its
                     own word and count, which fails nothing;
    within a tenth   its interval lies above 0.9;
    unresolved       anything else, printed with its half-width, the
                     smallest change the rounds could have seen there.

The count line, after the cells, counts the cells held within a tenth and
gives the median and the widest half-width of the unresolved ones; the
line after it is the verdict's. A pass (0) claims that the rounds saw no
loss, and a tenth only of the cells the count line holds.

--suites says what the two builds carry. `same`: one suite over each
engine, as `pair-gate.sh --build-base` builds a base wherever the head's
suite builds over the base's engine, so the comparators are one code in
both builds and whatever their cells read is the sitting's. An engine cell
is held to the lean of the comparators in its pass: the lowest median of
the comparators' cells of its workload, its rung and its direction (a rate
apart from a latency) read in the same sittings, capped at one. A cell whose interval lies below one
and not below that lean is `leaned`, printed with the comparator's cell it
leaned no further than, counted apart and judged neither way; a cell
wholly below the lean is worse as ever. `differ`: each build carries its
own suite, the comparators are not known to be one code, no lean is taken
from them, and what follows holds.

Under `differ` the comparators are the pairing's control only while they
are one code in both builds. A change that redefines a comparator's arm
moves its cells between the builds, and with one rep a round every arm's
first timed phase, its ordered load, runs straight after one other arm's
whole pass in every round of both builds (`run::rep_order`; the first arm's after
the last arm's warmup). So where a comparator has a cell at a rung that
reads worse, the read says that the comparators are no control of this
pairing, and an engine cell of the ordered load of the arm that follows
that comparator in the order the sitting recorded (`order`: the plan
file's lines, or a `run`'s --arms) is withheld at that rung: printed with
its interval, named with the comparator, counted apart, and judged
neither way, since the two builds handed it a different machine. It is
the one cell withheld: the same cell with no comparator moved, or a
later phase, or an arm further down the order, is judged as any other.
A sitting that recorded no order withholds nothing, and says so.

Every cell is printed, worst median first; the bytes a phase wrote and kept
are printed after them, head's over base's, and judged by nothing. A cell only the head's rows
hold is printed as new and judged by nothing; one the base's rows hold
and the head's hold in no round is a check that did not run, unless
--removed names its quantity with a reason. The exit is 1 where an engine
cell is worse, else 0; and 2, with words, where the read has not earned a
verdict: a sitting with no record, a row cut short, with no measurements
or naming a cell twice, a row that is not its sitting's plan or holds a
killed pass, a phase that did no operation or a load's count of bytes that
read none, a sitting whose two binaries are one (but under --itself, the
red input's control, which refuses two; --control, two builds of one
engine, refuses one), no --suites, a sitting short of the rounds it
recorded or of the other's
count, a cell not in sittings of both orders, a cell both builds measured
with a ratio in fewer rounds than recorded (but the rounds a row says it
refused the cold reads in), a cold cell refused in every round, a
declared removal still measured or with no reason, no engine cell, a
family whose rounds give no interval at its level (the fewest that do
named), or, with no cell worse, not one engine cell held within a tenth
or better ("not judged to a tenth"; but under --itself or --control, a
control, whose pass claims a tenth of no cell). Anything else that stops the script is 2 as well (`entry`),
never the 1 of a traceback. `widths` prints the half-widths the
signed-rank and the order statistics' intervals give the engine cells,
by kind of quantity: the count the estimator was chosen by. `least`
prints the fewest rounds a sitting needs for the engine cells of one
process's row.

`rows` writes one build's rows of `run` sittings as rows under
OUTDIR/quick/, one a machine, each cell's samples the rounds' in the
order they ran, and every list a row keeps (its kills, its refusals) the
processes' together, and prints each row's path: the series' gate reads
each against the banked rows of its class as a report of drift, and the
figures are drawn from them. Exit 2 where a sitting holds no whole round
of that build, or its rows, on any machine, are of two commits.
"""
import math
import os
import re
import subprocess
import sys
import json
import glob
import hashlib
import shutil

ROW = re.compile(r"^(\S+ \S+)\s+(-?[\d.]+|NaN|nan)\s+(-?[\d.]+|NaN|nan)\s+")
TENTH = 0.9
EXIT_WORSE, EXIT_ERROR = 1, 2
# The workload of the cold point reads, whose cell a row may refuse in a
# round and say so (`run::COLD_WORKLOAD`).
COLD_WORKLOAD = "read-cold"
# The first timed phase of an arm's pass, the one that runs straight
# after the pass of the arm before it (`run::pass_w`).
FIRST_PHASE = "load"
ALPHA = 0.05
# The arm of the floors, the machine's controls (`run::FLOOR_ARM`).
FLOOR_ARM = "floor"
# What the two builds of a pairing carry: one suite over each engine
# (`same`), as `pair-gate.sh --build-base` builds a base, or each its own
# (`differ`).
SUITES = ("same", "differ")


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


class Refused(Exception):
    """A sitting the read cannot take, with the words that say why: it
    exits 2, the verdict of a check that did not run."""


def valid(x):
    """A value a ratio can be taken of: none, zero, a negative and NaN
    are no measurement."""
    return x is not None and not math.isnan(x) and x > 0


def measured(quantity, x):
    """Whether a cell holds a measurement: a value a ratio can be taken of
    for a quantity with a direction, and for a count judged by nothing
    (`higher_is_better` none) any number, zero included -- a count of work
    in flight that read none in every round was measured, and read so."""
    if higher_is_better(quantity) is None:
        return x is not None and not math.isnan(x)
    return valid(x)


def is_ops(q):
    """Whether a quantity is a phase's operations (`run::is_ops`): `ops`,
    under a thread suffix (`ops_3t`) or a lag suffix (`ops_upd10pct`) or
    none."""
    return re.fullmatch(r"ops(_\d+t|_(?:lag|upd)\d+pct)?", q) is not None


# The disk-byte counts a load reads from a counter of the machine's or the
# process's, which a load that wrote anything reads above zero (the
# remainder, `fs_bytes_per_byte`, may lie below it).
BYTE_COUNTS = ("device_bytes_per_byte", "handed_bytes_per_byte", "bytes_on_disk_per_byte")


def nothing_measured(quantity, samples):
    """Why a cell that holds samples measured nothing, or none: a phase
    that did no operation in a rep, whose rate reads as one that did, or a
    count of a load's bytes that read none."""
    q = quantity.split(" ", 1)[-1]
    if is_ops(q) and any(x == 0 for x in samples):
        return "a phase that did no operation"
    if q in BYTE_COUNTS and any(x is not None and x <= 0 for x in samples):
        return "a load whose bytes read none"
    return None


def row_of(stem):
    """The one row of a `run` process under STEM.row, read whole, or a
    refusal that says what is wrong with it."""
    # A run of some passes files its row under passes/ (`bench run
    # --passes`), as a pairing of two builds that do not name the same
    # passes is run, and a run under a limit on a mix's length under
    # limited/ beneath that (`bench run --pass-limit`), as the pricing of
    # the limit's check runs.
    found = [
        p
        for sub in ([], ["passes"], ["limited"], ["passes", "limited"])
        for p in glob.glob(os.path.join(stem + ".row", *sub, "*", "*.json"))
    ]
    if len(found) != 1:
        raise Refused(f"{stem}.row holds {len(found)} rows, not one")
    try:
        with open(found[0]) as f:
            row = json.load(f)
    except (OSError, ValueError) as e:
        raise Refused(f"{found[0]} is no whole row: {e}")
    if not isinstance(row, dict) or not isinstance(row.get("measurements"), list):
        raise Refused(f"{found[0]} holds no measurements")
    return row


def cells_of(stem, kind, size):
    """{(arm, quantity, size): value} of one whole process, or none for a
    process that did not end well: an `ab` table read whole at STEM.out, or
    the row under STEM.row of a `run` the sitting recorded as ended
    (STEM.ok), its value a cell's median over the reps the row holds, none
    where the row holds no sample of it. A row that ended well but cannot
    be read, or names one cell twice, is refused (`Refused`)."""
    if kind == "ab":
        arms, got = parse(stem + ".out")
        if got is None:
            return None
        return {(arms[i], q, size): v[i] for q, v in got.items() for i in (0, 1)}
    if not os.path.exists(stem + ".ok"):
        return None
    row = row_of(stem)
    got = {}
    for m in row["measurements"]:
        # A floor has no rung: its cells are at size 0.
        k = (m["arm"], f"{m['workload']} {m['quantity']}", m.get("size") or 0)
        if k in got:
            raise Refused(f"{stem}.row names {k} twice")
        xs = [x for x in m.get("samples") or [] if x is not None]
        got[k] = median(xs) if xs else None
    return got


def plan_of(row):
    """The arms and rungs a row measured: (arm, size) of every cell with a
    rung."""
    return {(m["arm"], m["size"]) for m in row["measurements"] if m.get("size")}


def higher_is_better(quantity):
    """The direction of a quantity, or none for one that is no measure of
    the engine: the prime is the host's, and a count is not a rate."""
    workload, q = quantity.split(" ", 1)
    # An `ab` table's `count NAME` is a counter of the engine's, summed
    # over the pass, whatever its name ends in (`count upkeep_cpu_us`).
    if workload in ("prime", "bound-start", "count"):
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


def verdict(by_sitting, conf=0.95, estimator="signed-rank"):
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
    if iv[0] > 1 / TENTH and all(median(rs) > 1.0 for rs in by_sitting):
        return "better", iv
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


def digest(path):
    """A binary's content, by its SHA-256: the sitting's record of what it
    paired."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def recorded(out):
    """What a sitting recorded of itself: {first, kind, args, rounds, ...}."""
    path = os.path.join(out, "sitting.txt")
    if not os.path.isdir(out):
        raise Refused(f"no sitting at {out}")
    try:
        with open(path) as f:
            lines = dict(l.split(" ", 1) if " " in l else (l, "") for l in f.read().splitlines())
    except OSError:
        raise Refused(f"{out} holds no sitting.txt")
    words = lines.get("process", "").split()
    try:
        rounds = int(lines.get("rounds", ""))
    except ValueError:
        raise Refused(f"{path} records no count of rounds")
    plan = None
    if "plan" in lines:
        plan = {(a, int(z)) for a, z in (p.split(":") for p in lines["plan"].split())}
    # The order the arms ran in, where the sitting says: the line it
    # recorded, or the --arms of a `run` that was given no plan.
    order = None
    if lines.get("order"):
        order = lines["order"].split(",")
    elif words[:1] == ["run"] and "--arms" in words[:-1]:
        order = words[words.index("--arms") + 1].split(",")
    return {
        "first": lines.get("first", ""),
        "kind": words[0] if words else "",
        "args": words[1:],
        "rounds": rounds,
        "plan": plan,
        "order": order,
        "digests": (lines.get("base_sha256"), lines.get("head_sha256")),
        "key": (lines.get("base_sha256"), lines.get("head_sha256"), lines.get("set"), lines.get("process"), lines.get("plan"),
                lines.get("head_args")),
    }


class Sitting:
    """A sitting read: its rounds' ratios a cell, and what each build's
    rounds held."""

    def __init__(self, out):
        rec = recorded(out)
        self.out, self.first, self.rounds = out, rec["first"], rec["rounds"]
        # The two binaries' contents as the sitting recorded them, none
        # where it recorded none.
        self.digests = rec["digests"]
        self.order = rec["order"]
        size = ab_size(rec["args"]) if rec["kind"] == "ab" else None
        nums = sorted({int(f.split("-")[0]) for f in os.listdir(out) if re.match(r"^\d+-(base|head)\.(out|ok)$", f)})
        self.ratios = {}
        # The bytes a phase wrote and kept, head's over base's, a round at a
        # time: printed, and judged by nothing.
        self.bytes = {}
        # Every cell a build's rounds held a value of, and the rounds of
        # each cell a build's row refused its cold reads in.
        self.seen = {"base": set(), "head": set()}
        self.refused = {"base": {}, "head": {}}
        # The rounds a cell has no ratio in that a row says why: its cold
        # reads refused there (`cold_refused`), the one absence a row
        # records.
        self.excused = {}
        # Of those, the rounds each build's row named the cell's arm and
        # rung in: a head that made its cold reads harder to take cold
        # shows as its count beside the base's.
        self.excused_by = {}
        self.whole = 0
        for r in nums:
            got = {}
            cold = {"base": set(), "head": set()}
            for name in ("base", "head"):
                stem = os.path.join(out, f"{r}-{name}")
                cells = cells_of(stem, rec["kind"], size)
                if cells is None:
                    break
                if rec["kind"] == "ab":
                    for k, v in cells.items():
                        why = nothing_measured(k[1], [v])
                        if why:
                            raise Refused(f"round {r} of {out}: {name}'s table holds {why}: {k[1]} of {k[0]} at {k[2]}")
                if rec["kind"] == "run":
                    row = row_of(stem)
                    if row.get("killed"):
                        raise Refused(f"round {r} of {out}: {name}'s row holds a pass the bound killed")
                    for m in row["measurements"]:
                        why = nothing_measured(m["quantity"], m.get("samples") or [])
                        if why:
                            raise Refused(f"round {r} of {out}: {name}'s row holds {why}: "
                                          f"{m['workload']} {m['quantity']} of {m['arm']} at {m.get('size')}")
                    if rec["plan"] is not None and plan_of(row) != rec["plan"]:
                        miss = sorted(rec["plan"] - plan_of(row))
                        more = sorted(plan_of(row) - rec["plan"])
                        raise Refused(f"round {r} of {out}: {name}'s row is not the plan (missing {miss}, beyond it {more})")
                    for c in row.get("cold_refused") or []:
                        k = (c["arm"], c["size"])
                        self.refused[name][k] = self.refused[name].get(k, 0) + 1
                        cold[name].add(k)
                got[name] = cells
            if len(got) < 2:
                continue
            self.whole += 1
            b, h = got["base"], got["head"]
            for name, cells in got.items():
                self.seen[name] |= {k for k, v in cells.items() if measured(k[1], v)}
            for k in sorted(b.keys() & h.keys()):
                up = higher_is_better(k[1])
                if k[1].endswith("_per_byte") and valid(b[k]) and valid(h[k]):
                    self.bytes.setdefault(k, []).append(h[k] / b[k])
                if up is None or not valid(b[k]) or not valid(h[k]):
                    named = [n for n in ("base", "head") if (k[0], k[2]) in cold[n]]
                    if up is not None and k[1].startswith(COLD_WORKLOAD + " ") and named:
                        self.excused[k] = self.excused.get(k, 0) + 1
                        by = self.excused_by.setdefault(k, {"base": 0, "head": 0})
                        for n in named:
                            by[n] += 1
                    continue
                self.ratios.setdefault(k, []).append(h[k] / b[k] if up else b[k] / h[k])
        if self.whole != self.rounds:
            raise Refused(f"{out} holds {self.whole} whole rounds of the {self.rounds} it recorded")
        # Every cell with a direction that both builds measured has a ratio
        # in every round, or the rows say why it has none: a cell the two
        # builds measured only in different rounds, or one with rounds
        # missing, would otherwise be read on fewer rounds, or none, in
        # silence.
        short = sorted(
            k
            for k in self.seen["base"] & self.seen["head"]
            if higher_is_better(k[1]) is not None
            and len(self.ratios.get(k, [])) + self.excused.get(k, 0) != self.whole
        )
        if short:
            k = short[0]
            raise Refused(
                f"{out}: {len(short)} cells both builds measured have a ratio in fewer rounds than the "
                f"{self.whole} recorded, as {k} in {len(self.ratios.get(k, []))}"
            )


def sitting(out):
    """{(arm, quantity, size): [ratio a round]} of a sitting's whole
    rounds, and the order it ran in."""
    st = Sitting(out)
    return st.ratios, st.first


def run(base, head, out, first, rounds, sets, process, plan=None, arms=None, head_args=()):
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
    record = {
        "first": first,
        "base": base,
        "head": head,
        "base_sha256": digest(base),
        "head_sha256": digest(head),
        "set": " ".join(sets),
        "rounds": str(rounds),
        "process": " ".join(process),
    }
    if plan is not None:
        record["plan"] = " ".join(f"{a}:{z}" for a, z in sorted(plan))
    if head_args:
        record["head_args"] = " ".join(head_args)
    if arms:
        # The order the plan gives its arms, which a run takes them in:
        # what `read` needs to say which arm's pass a phase came after.
        record["order"] = ",".join(arms)
    # A round is kept only where the sitting before was of the same two
    # binaries, the same variables, the same process and the same plan:
    # anything else under OUT is another pairing's, and goes.
    try:
        before = recorded(out)["key"]
    except Refused:
        before = None
    now = (record["base_sha256"], record["head_sha256"], record["set"], record["process"], record.get("plan"),
           record.get("head_args"))
    if before != now:
        stale = [f for f in os.listdir(out) if re.match(r"^\d+-(base|head)\.", f)]
        if stale:
            n = len({f.split("-")[0] for f in stale})
            print(f"alternate: {out} held {n} rounds of another pairing; removed", file=sys.stderr)
            for f in stale:
                p = os.path.join(out, f)
                shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    with open(os.path.join(out, "sitting.txt"), "w") as f:
        f.write("".join(f"{k} {v}\n" for k, v in record.items()))
    for r in range(1, rounds + 1):
        for name, binary in order:
            stem = os.path.join(out, f"{r}-{name}")
            try:
                if cells_of(stem, kind, size) is not None:
                    continue
            except Refused:
                pass
            cmd = [binary, kind] + args + (list(head_args) if name == "head" else [])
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
            try:
                whole = rc == 0 and cells_of(stem, kind, size) is not None
            except Refused as err:
                print(f"alternate: round {r}, {name}: {err}", file=sys.stderr)
                whole = False
            if not whole:
                print(f"alternate: round {r}, {name}: exit {rc}; see {stem}.err", file=sys.stderr)
                return EXIT_ERROR
        print(f"alternate: round {r} of {rounds}", file=sys.stderr, flush=True)
    return 0


def removed_of(path):
    """The quantities a change removes on purpose, `workload quantity` a
    line with its reason after a `#`: none where no file is named."""
    if path is None:
        return {}
    out = {}
    try:
        with open(path) as f:
            for line in f:
                body, _, why = line.partition("#")
                # An arm's removal is the gate's to read (a line `arm NAME`).
                if body.strip() and not body.strip().startswith("arm "):
                    if not why.strip():
                        raise Refused(f"{path}: `{body.strip()}` is declared removed with no reason")
                    out[" ".join(body.split())] = why.strip()
    except OSError as e:
        raise Refused(f"{path}: {e}")
    return out


def least_rounds(conf):
    """The fewest rounds a sitting can run for two sittings' pooled rounds
    to give a cell an interval at `conf`: the signed-rank test's smallest
    tail, 2^-n, at most half of 1 - conf."""
    n = 1
    while 2.0 ** -n > (1 - conf) / 2:
        n += 1
    return (n + 1) // 2


def least(rowdir):
    """The fewest rounds a sitting needs for a pairing of the rows a `run`
    wrote under ROWDIR: its engine cells' family, at `least_rounds`."""
    if not rowdir.endswith(".row"):
        raise Refused(f"{rowdir} is no process's rows (STEM.row)")
    row = row_of(rowdir[: -len(".row")])
    m = sum(
        1
        for x in row.get("measurements", [])
        if engine(x["arm"]) and higher_is_better(f"{x['workload']} {x['quantity']}") is not None
    )
    if m == 0:
        raise Refused(f"{rowdir} holds no engine cell")
    return least_rounds(1 - ALPHA / m)


def held_cells(dirs, removed=None, itself=None):
    """{cell: [(first, ratios) a sitting]} and what the read says beside
    it (`notes`), or a refusal (`Refused`). A sitting whose two binaries
    are one, byte for byte, paired nothing with anything: refused, unless
    the read is of a build against itself on purpose (`itself`, the red
    input's control), which a sitting of two builds is refused as; with
    `itself` none the binaries are not asked about (`widths`)."""
    sittings = [Sitting(d) for d in dirs]
    if not sittings or not all(s.whole for s in sittings):
        raise Refused("a sitting holds no whole round")
    for s in sittings:
        b, h = s.digests
        if b is None or h is None or itself is None:
            continue
        if b == h and not itself:
            raise Refused(f"{s.out} paired one binary with itself (sha256 {b[:12]}): the base is the head, "
                          f"and nothing was paired")
        if b != h and itself:
            raise Refused(f"{s.out} paired two binaries, where the read was asked for one against itself")
    counts = {s.rounds for s in sittings}
    if len(counts) > 1:
        raise Refused("the sittings ran different counts of rounds: " + ", ".join(f"{s.out} {s.rounds}" for s in sittings))
    held = {}
    # The sittings each cell was read in: a slice's, on machines of its own.
    sources = {}
    for s in sittings:
        for k, v in s.ratios.items():
            held.setdefault(k, []).append((s.first, v))
            sources.setdefault(k, set()).add(s.out)
    # Every cell in a sitting of each order: a cell one order alone has
    # read is the order's as much as the change's.
    lone = [k for k, v in held.items() if {f for f, _ in v} != {"base", "head"}]
    if lone:
        raise Refused(f"{len(lone)} cells are not in a sitting of each order, as {lone[0]}")
    # A cell the base's rows hold and the head's hold in no round did not
    # run in the head, unless the change declares it removed; one only the
    # head's hold is new. A declared removal the head still holds is no
    # removal.
    removed = removed or {}
    base = set().union(*(s.seen["base"] for s in sittings))
    head = set().union(*(s.seen["head"] for s in sittings))
    missing = sorted(k for k in base - head if k[1] not in removed)
    if missing:
        raise Refused(f"{len(missing)} cells the base measured the head never did: " + ", ".join(map(str, missing[:8])))
    kept = sorted(q for q in removed if any(k[1] == q for k in head))
    if kept:
        raise Refused(f"declared removed and still measured by the head: {', '.join(kept)}")
    # A cold cell a build's rows refused in every round has no measure of
    # that build.
    for s in sittings:
        for name, ref in s.refused.items():
            every = sorted(k for k, n in ref.items() if n >= s.whole)
            if every:
                raise Refused(f"{s.out}: {name}'s cold cells refused in every round: {every}")
    excused = {}
    for s in sittings:
        for k, by in s.excused_by.items():
            e = excused.setdefault(k, {"base": 0, "head": 0, "of": 0})
            e["base"] += by["base"]
            e["head"] += by["head"]
    for k, e in excused.items():
        e["of"] = sum(s.whole for s in sittings)
    notes = {
        "orders": [s.order for s in sittings],
        "new": sorted(head - base),
        "removed": sorted(k for k in base - head),
        "excused": excused,
        "sources": {k: frozenset(v) for k, v in sources.items()},
        "bytes": {k: [r for s in sittings for r in s.bytes.get(k, [])] for k in sorted(set().union(*(s.bytes for s in sittings)))},
    }
    return held, notes


def lean_key(k, sources):
    """The pass a cell is of, for the lean it is held to: its workload, its
    rung and its direction, a rate apart from a latency, in the sittings it
    was read in, since a comparator read on another machine leaned with
    that machine."""
    return k[1].split(" ", 1)[0], k[2], higher_is_better(k[1]), sources[k]


def comparator(arm):
    """An arm of the control that runs the passes the engine's arms do:
    neither the engine's nor a floor, whose workloads are its own."""
    return not engine(arm) and arm != FLOOR_ARM


def read(dirs, removed_path=None, itself=False, suites="differ", control=False):
    estimator = "signed-rank"
    if suites not in SUITES:
        print(f"alternate: the builds' suites are {' or '.join(SUITES)}, not {suites!r}", file=sys.stderr)
        return EXIT_ERROR
    try:
        held, notes = held_cells(dirs, removed_of(removed_path), itself)
    except Refused as e:
        print(f"alternate: {e}", file=sys.stderr)
        return EXIT_ERROR
    family = [k for k in held if engine(k[0])]
    if not family:
        print("alternate: no cell of an engine arm", file=sys.stderr)
        return EXIT_ERROR
    conf = 1 - ALPHA / len(family)
    pooled = min(sum(len(r) for _, r in held[k]) for k in family)
    if signed_rank_interval([1.0] * pooled, conf) is None:
        print(f"alternate: {pooled} rounds give no interval at {conf:.7f}, the level of {len(family)} cells; "
              f"a sitting needs at least {least_rounds(conf)}", file=sys.stderr)
        return EXIT_ERROR
    rows_out = []
    for k, v in held.items():
        rs = [r for _, r in v]
        verd, iv = verdict(rs, conf, estimator)
        if not engine(k[0]):
            verd = "control " + verd
        rows_out.append((median([x for r in rs for x in r]), k, verd, iv, sum(len(r) for r in rs)))
    # Where both builds carry one suite, a comparator is one code in both,
    # so whatever its cells read is the sitting's: each engine cell is held
    # to the lean of the comparators in its pass, the lowest median of
    # their cells of its workload, rung and direction, and a loss no larger
    # than that lean is no loss the rounds resolved (`leaned`). A lean
    # above one holds nothing.
    lean = {}
    if suites == "same":
        for med, k, verd, iv, n in rows_out:
            if comparator(k[0]) and k[2]:
                key = lean_key(k, notes["sources"])
                if key not in lean or (med, k[0], k[1]) < lean[key]:
                    lean[key] = (med, k[0], k[1])
    leaned = {}
    for i, (med, k, verd, iv, n) in enumerate(rows_out):
        by = lean.get(lean_key(k, notes["sources"])) if verd == "worse" else None
        # (A cell worse lies below one, so a lean at one or above holds
        # it nowhere.)
        if by and iv[1] >= by[0]:
            leaned[k] = by
            rows_out[i] = (med, k, "leaned", iv, n)
    # Where the builds carry two suites, a comparator with a cell worse at
    # a rung is not one code in both builds there, and the ordered load of
    # the engine arm that follows it in a sitting's order ran after a
    # different pass in each build: withheld, and named with the
    # comparator.
    moved = set()
    if suites == "differ":
        moved = {(k[0], k[2]) for _, k, verd, _, _ in rows_out if verd == "control worse" and k[2]}
    after = {}
    for order in notes["orders"]:
        if not order or len(order) < 2:
            continue
        for i, arm in enumerate(order):
            if engine(arm):
                after.setdefault(arm, set()).add(order[i - 1])
    withheld = {}
    for i, (med, k, verd, iv, n) in enumerate(rows_out):
        if not engine(k[0]) or k[1].split(" ", 1)[0] != FIRST_PHASE:
            continue
        by = sorted(c for c in after.get(k[0], ()) if (c, k[2]) in moved)
        if by:
            withheld[k] = by
            rows_out[i] = (med, k, "withheld", iv, n)
    rows_out.sort(key=lambda r: (r[0], r[1]))
    print(f"{len(family)} engine cells, each interval at {conf:.7f} (family-wise {ALPHA}, {estimator}); "
          f"{len(held) - len(family)} control cells beside them at the same level")
    if suites == "same":
        print("one suite in both builds: the comparators are one code, and an engine cell is held to the lean of "
              "the comparators in its pass")
    else:
        print("two suites, one a build: a comparator is not known to be one code in both, and is held to that")
    print(f"{'arm':<22} {'quantity':<40} {'size':>8} {'median':>8} {'interval':>17} {'half':>7} {'n':>4}  verdict")
    tally = {}
    # The half-widths of the engine cells the rounds left unresolved: what
    # a pass did not look at closely enough to see.
    loose = []
    for med, k, verd, iv, n in rows_out:
        tally[verd] = tally.get(verd, 0) + 1
        if verd == "unresolved":
            loose.append(half_width(iv))
        ivs = f"[{iv[0]:.3f}, {iv[1]:.3f}]" if iv else "[none]"
        hw = f"{100 * half_width(iv):6.1f}%" if iv else "   none"
        mark = {"worse": "  WORSE", "better": "  BETTER BY A TENTH"}.get(verd, "")
        if verd == "withheld":
            mark = f", its load after {', '.join(withheld[k])}'s pass"
        if verd == "leaned":
            by = leaned[k]
            mark = f", no further than {by[1]}'s {by[2]} at {by[0]:.3f}x in its pass"
        print(f"{k[0]:<22} {k[1]:<40} {k[2]:>8} {med:7.3f}x {ivs:>17} {hw:>7} {n:>4}  {verd}{mark}")
    if notes["bytes"]:
        print(f"\n{len(notes['bytes'])} cells of bytes, head's over base's: judged by nothing")
        for k, rs in notes["bytes"].items():
            print(f"  {k[0]:<22} {k[1]:<40} {k[2]:>8} {median(rs):7.3f}x")
    for word, ks in (("new, with no base to pair it with", notes["new"]), ("removed, declared", notes["removed"])):
        if ks:
            print(f"\n{len(ks)} cells {word}: judged by nothing")
            for k in ks:
                print(f"  {k[0]:<22} {k[1]:<40} {k[2]:>8}")
    if notes["excused"]:
        print(f"\n{len(notes['excused'])} cold cells judged on the rounds their reads were taken cold in; "
              f"the rounds each build's row refused them in:")
        for k, e in sorted(notes["excused"].items()):
            print(f"  {k[0]:<22} {k[1]:<40} {k[2]:>8}  base {e['base']}, head {e['head']} of {e['of']}")
    if moved:
        arms = sorted({a for a, _ in moved})
        print(f"\n{tally.get('control worse', 0)} control cells read worse, of {', '.join(arms)}: a comparator that "
              f"moved between the builds is no control of this pairing")
        if withheld:
            print(f"{len(withheld)} engine cells withheld, judged neither way: the ordered load timed straight after "
                  f"such a comparator's pass, which the two builds ran after different passes")
            for k in sorted(withheld):
                print(f"  {k[0]:<22} {k[1]:<40} {k[2]:>8}  after {', '.join(withheld[k])}")
        if not all(notes["orders"]):
            print("a sitting recorded no order of its arms: nothing of it is withheld")
    if leaned:
        print(f"\n{len(leaned)} engine cells below one no further than the lean of the comparators in their pass, "
              f"one code in both builds: the sitting's lean, judged neither way")
    print()
    pct = lambda h: "no interval" if h == math.inf else f"{100 * h:.1f}%"
    widths_said = ""
    if loose:
        loose.sort()
        widths_said = (f", a loss under their half-widths not seen: median {pct(loose[(len(loose) - 1) // 2])}, "
                       f"widest {pct(loose[-1])}")
    print(f"{len(family)} engine cells: {tally.get('worse', 0)} worse; {tally.get('within', 0)} held within a tenth, "
          f"{tally.get('better', 0)} better by more than a tenth; {tally.get('unresolved', 0)} unresolved{widths_said}"
          + (f"; {len(leaned)} within their pass's lean" if leaned else "")
          + (f"; {len(withheld)} withheld" if withheld else ""))
    if tally.get("worse"):
        return EXIT_WORSE
    # One build against itself is a control: its pass claims that no cell
    # read worse with nothing changed, and a tenth of no cell. At the
    # fewest rounds a red input runs, a cell's interval is the range of
    # its ratios, and the head against itself at ten thousand keys had not
    # one of 59 cells narrower than a tenth where the liar beside it read
    # five worse.
    if itself:
        print("no cell worse, one build against itself: a control, which claims a tenth of no cell")
        return 0
    # Two builds of one engine, the suite moved between them (`control`),
    # are a control of the same kind: no cell worse, and a tenth of none.
    if control:
        print("no cell worse, two builds of one engine: a control, which claims a tenth of no cell")
        return 0
    # What a pass claims is that the rounds saw no loss, and of the cells
    # it counted, that they held within a tenth. Where it held not one
    # engine cell within a tenth, or better by more, the pairing judged
    # nothing: every cell is one the rounds could not tell from a loss of
    # a tenth, however narrow its interval, and a pass would claim a tenth
    # of no cell.
    if not tally.get("within", 0) + tally.get("better", 0):
        print(f"alternate: not judged to a tenth: not one of the {len(family)} engine cells was held within a "
              f"tenth", file=sys.stderr)
        return EXIT_ERROR
    print("no loss the rounds can see")
    return 0


def widths(dirs):
    """The half-widths each estimator gives the engine cells, by quantity:
    the count an estimator is chosen by."""
    try:
        held, _ = held_cells(dirs)
    except Refused as e:
        print(f"alternate: {e}", file=sys.stderr)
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


def rows(name, outdir, dirs):
    """One build's rounds as rows under OUTDIR/quick/: one row a machine,
    since a row's class is its machine's and the series reads a row against
    its own class's window."""
    by_machine = {}
    sha = None
    try:
        for d in dirs:
            rounds = sorted(int(f.split("-")[0]) for f in os.listdir(d) if re.match(rf"^\d+-{name}\.ok$", f))
            if not rounds:
                raise Refused(f"{d} holds no whole round of {name}")
            for r in rounds:
                row = row_of(os.path.join(d, f"{r}-{name}"))
                # One commit over every row, whatever its machine.
                if sha is None:
                    sha = row.get("sha")
                if row.get("sha") != sha:
                    raise Refused(f"rows of two commits, {sha} and {row.get('sha')}")
                mkey = json.dumps(row.get("machine"), sort_keys=True)
                if mkey not in by_machine:
                    by_machine[mkey] = (row, {})
                    for m in row["measurements"]:
                        by_machine[mkey][1][(m["workload"], m["arm"], m.get("size"), m["quantity"])] = m
                    continue
                merged, at = by_machine[mkey]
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
    except Refused as e:
        print(f"alternate: {e}", file=sys.stderr)
        return EXIT_ERROR
    os.makedirs(os.path.join(outdir, "quick"), exist_ok=True)
    for i, (merged, _) in enumerate(by_machine.values()):
        sha = str(merged.get("sha", ""))[:7]
        path = os.path.join(outdir, "quick", f"{merged.get('utc', '00000000T000000Z')}-{sha}.json")
        if os.path.exists(path):
            path = path[:-5] + f"-{i}.json"
        with open(path, "w") as f:
            json.dump(merged, f, indent=1, ensure_ascii=False)
            f.write("\n")
        print(path)
    return 0


def self_test():
    import io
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
    assert higher_is_better("count upkeep_cpu_us") is None
    assert higher_is_better("count wal_ahead_wait_us") is None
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
    assert verdict([down, down], estimator="order")[0] == "worse"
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
            open(os.path.join(d, "sitting.txt"), "w").write(f"first {first}\nrounds {rounds}\nprocess ab --size 10000\n")
            for r in range(1, rounds + 1):
                j = 1 + jit * ((r * 7) % 5 - 2)
                open(os.path.join(d, f"{r}-base.out"), "w").write(tbl(1000, 500))
                open(os.path.join(d, f"{r}-head.out"), "w").write(tbl(1000 * j * slow, 500 * j * control))
            dirs.append(d)
        return dirs

    def said_by(f, *a):
        old, sys.stdout = sys.stdout, io.StringIO()
        olde, sys.stderr = sys.stderr, io.StringIO()
        try:
            f(*a)
            return sys.stdout.getvalue() + sys.stderr.getvalue()
        finally:
            sys.stdout, sys.stderr = old, olde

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
    assert quiet(read, sittings(1.0, 0.01)) == 0
    assert quiet(read, sittings(0.95, 0.05)) == EXIT_WORSE
    # Bytes that doubled are said, and are no cell of the family.
    doubled = sittings(1.0, 0.01)
    for d in doubled:
        for f in os.listdir(d):
            if f.endswith(".out"):
                n = 2 if "head" in f else 1
                text = open(os.path.join(d, f)).read()
                row = f"load device_bytes_per_byte    {n:.4f}   1.0000   1.0x 0/1 1.000\n"
                open(os.path.join(d, f), "w").write(text.replace("read p99_us", row + "read p99_us"))
    said = said_by(read, doubled)
    assert re.search(r"supdb +load device_bytes_per_byte +10000 +2\.000x\n", said), said
    assert "cells of bytes" in said and "2 engine cells: 0 worse" in said, said
    assert "cells of bytes" not in said_by(read, sittings(1.0, 0.01))
    # With every engine cell unresolved the read saw a tenth nowhere: not
    # judged to a tenth, and no pass. With one cell held, it passes, and
    # says the widths of the rest.
    assert quiet(read, sittings(1.0, 0.2)) == EXIT_ERROR
    said = said_by(read, sittings(1.0, 0.2))
    assert "not judged to a tenth: not one of the 2 engine cells" in said and "no loss the rounds can see" not in said, said
    # Narrow is not held: two cells centred a twentieth under one, their
    # intervals under a tenth wide and reaching below 0.9, are unresolved
    # both, and a pairing that held no cell within a tenth judged nothing.
    lean = []
    for first in ("base", "head"):
        d = tempfile.mkdtemp()
        open(os.path.join(d, "sitting.txt"), "w").write(f"first {first}\nrounds 12\nprocess ab --size 10000\n")
        one = lambda a: (
            "quantity      supdb   lmdb   B/A B above A sign p\n"
            f"read reads_per_s    {a:.4f}   500.0000   1.0x 0/1 1.000\n\n"
            "1 quantities: 0 marked *\n"
        )
        for r in range(1, 13):
            j = 0.95 * math.exp(0.22 * (((r * 7) % 5) - 2) / 2)
            open(os.path.join(d, f"{r}-base.out"), "w").write(one(1000))
            open(os.path.join(d, f"{r}-head.out"), "w").write(one(1000 * j))
        lean.append(d)
    held, _ = held_cells(lean)
    v, iv = verdict([r for _, r in held[("supdb", "read reads_per_s", 10000)]], 1 - ALPHA / 1)
    assert v == "unresolved" and half_width(iv) < 1 / TENTH - 1 and iv[0] < TENTH < 1 < iv[1], (v, iv)
    assert quiet(read, lean) == EXIT_ERROR
    assert "0 held within a tenth" in said_by(read, lean) and "not judged to a tenth" in said_by(read, lean)
    assert "2 engine cells: 0 worse; 0 held within a tenth, 0 better by more than a tenth; 2 unresolved, " \
        "a loss under their half-widths not seen: median " in said, said
    said = said_by(read, sittings(1.0, 0.01))
    assert "2 engine cells: 0 worse; 2 held within a tenth, 0 better by more than a tenth; 0 unresolved\n" in said, said
    assert said.rstrip().endswith("no loss the rounds can see"), said
    # A cell worse is worse whatever the widths of the rest.
    assert "no loss the rounds can see" not in said_by(read, sittings(0.85, 0.01))
    held, _ = held_cells(sittings(1.0, 0.2))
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
    assert "(family-wise 0.05, signed-rank)" in said, said
    # The two estimators differ where the rounds are skewed.
    skew = [0.90, 0.97, 0.98, 0.985, 0.99, 0.995, 1.0, 1.005, 1.01, 1.02, 1.03, 1.2]
    assert interval(skew) != signed_rank_interval(skew)
    assert verdict([skew[:6], skew[6:]])[1] == signed_rank_interval(skew)
    assert verdict([skew[:6], skew[6:]], estimator="order")[1] == interval(skew)
    # The family's size sets the level: eight rounds over both sittings
    # give a cell of four an interval and a cell of eight none; a read whose
    # family's rounds give none is no verdict, and says the fewest that do.
    held, _ = held_cells(sittings(1.0, 0.0, rounds=4))
    cell = [r for _, r in held[("supdb", "read reads_per_s", 10000)]]
    assert verdict(cell, 1 - ALPHA / 4)[1] is not None
    assert verdict(cell, 1 - ALPHA / 8)[1] is None
    assert least_rounds(1 - ALPHA / 2) == 4 and least_rounds(1 - ALPHA / 8) == 5
    # 1,444 cells: a tail of 1.73e-5, which 2^-16 is the first power under.
    assert least_rounds(1 - ALPHA / 1444) == 8
    assert quiet(read, sittings(1.0, 0.0, rounds=3)) == EXIT_ERROR
    said = said_by(read, sittings(1.0, 0.0, rounds=3))
    assert "a sitting needs at least 4" in said, said
    # Better by more than a tenth has its own word, and fails nothing.
    said = said_by(read, sittings(1.25, 0.01))
    assert " better  BETTER BY A TENTH" in said and "2 better by more than a tenth" in said, said
    assert quiet(read, sittings(1.25, 0.01)) == 0
    # A read with no engine arm's cell has no family, and no verdict.
    only = tempfile.mkdtemp()
    for first in ("base", "head"):
        d = os.path.join(only, first)
        os.makedirs(d)
        open(os.path.join(d, "sitting.txt"), "w").write(f"first {first}\nrounds 6\nprocess ab --size 10000\n")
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
    open(os.path.join(d, "sitting.txt"), "w").write("first head\nrounds 1\nprocess ab\n")
    open(os.path.join(d, "1-base.out"), "w").write("quantity a b\n")
    assert quiet(read, [sittings(1.0, 0.01)[0], d]) == EXIT_ERROR
    e = tempfile.mkdtemp()
    open(os.path.join(e, "sitting.txt"), "w").write("first base\nrounds 1\nprocess ab\n")
    assert quiet(read, [e, d]) == EXIT_ERROR
    # A sitting cut short of the rounds it recorded, and two sittings of
    # different counts, are no verdict.
    cut = sittings(1.0, 0.01)
    os.remove(os.path.join(cut[0], "12-head.out"))
    assert "holds 11 whole rounds of the 12 it recorded" in said_by(read, cut)
    assert quiet(read, [sittings(1.0, 0.01)[0], sittings(1.0, 0.01, rounds=13)[1]]) == EXIT_ERROR
    # No sitting.txt, or no sitting at all, is no verdict and no traceback.
    bare = sittings(1.0, 0.01)
    os.remove(os.path.join(bare[1], "sitting.txt"))
    assert "holds no sitting.txt" in said_by(read, bare)
    assert "no sitting at" in said_by(read, [bare[0], os.path.join(bare[0], "nowhere")])

    # Sittings of rows, written here as a `run` would leave them: a cell's
    # head and base values a round each, a plan, and a row's other fields.
    def row_sittings(base, head, rounds=10, plan=True, extra=None, text=None, order=None):
        """BASE and HEAD: {(workload, arm, size, quantity): value} or a
        function of the round to it; EXTRA: fields of the head's row;
        TEXT: a function (name, round) -> raw text in place of a row."""
        dirs = []
        for first in ("base", "head"):
            d = tempfile.mkdtemp()
            cells = {**(base if isinstance(base, dict) else base(1)), **(head if isinstance(head, dict) else head(1))}
            pl = sorted({(k[1], k[2]) for k in cells if k[2]})
            rec = f"first {first}\nrounds {rounds}\nprocess run --scale quick\n"
            if plan:
                rec += "plan " + " ".join(f"{a}:{z}" for a, z in pl) + "\n"
            if order:
                rec += "order " + ",".join(order) + "\n"
            open(os.path.join(d, "sitting.txt"), "w").write(rec)
            for r in range(1, rounds + 1):
                for name, src in (("base", base), ("head", head)):
                    vals = src if isinstance(src, dict) else src(r)
                    row = {"sha": "s", "machine": {"cpu_model": "m"}, "utc": "20261208T000000Z", "measurements": [
                        {"workload": k[0], "arm": k[1], "size": k[2] or None, "quantity": k[3],
                         "samples": v if isinstance(v, list) else [v]}
                        for k, v in vals.items()]}
                    if name == "head" and extra:
                        row.update(extra(r) if callable(extra) else extra)
                    os.makedirs(os.path.join(d, f"{r}-{name}.row", "quick"))
                    body = text(name, r) if text else None
                    open(os.path.join(d, f"{r}-{name}.row", "quick", "row.json"), "w").write(
                        body if body is not None else json.dumps(row))
                    open(os.path.join(d, f"{r}-{name}.ok"), "w").close()
            dirs.append(d)
        return dirs

    jit = lambda r: 1 + 0.01 * ((r * 7) % 5 - 2)
    cell = ("read", "supdb", 10000, "reads_per_s")
    ctl = ("read", "lmdb", 10000, "reads_per_s")
    both = {cell: 1000.0, ctl: 500.0}
    head = lambda r: {cell: 1000.0 * jit(r), ctl: 500.0 * jit(r)}
    assert quiet(read, row_sittings(both, head)) == 0
    # A cell the base measured and the head never did: absent, zero, null,
    # NaN, or the head's rows holding nothing of the arm. Each is a check
    # that did not run, the cell named.
    for h in (
        {ctl: 500.0},
        {cell: 0.0, ctl: 500.0},
        {cell: [None], ctl: 500.0},
        {cell: float("nan"), ctl: 500.0},
    ):
        said = said_by(read, row_sittings(both, h, plan=False))
        assert "the head never did" in said and "supdb" in said, (h, said)
        assert quiet(read, row_sittings(both, h, plan=False)) == EXIT_ERROR
    # A count judged by nothing that the head read zero in every round
    # and the base did not was measured: zero is its reading. Absent, null
    # or NaN it did not run, as a rate.
    count = ("bound-start", "supdb", 10000, "read_seal_in_flight")
    assert quiet(read, row_sittings({**both, count: 1.0}, lambda r: {**head(r), count: 0.0}, plan=False)) == 0
    for h in ({cell: 1000.0, ctl: 500.0}, {cell: 1000.0, ctl: 500.0, count: [None]}, {cell: 1000.0, ctl: 500.0, count: float("nan")}):
        said = said_by(read, row_sittings({**both, count: 1.0}, h, plan=False))
        assert "the head never did" in said and "read_seal_in_flight" in said, (h, said)
    # A comparator that moved between the builds, and the ordered load of
    # the arm after it: withheld, named, counted apart, and the exit the
    # other cells'. The same cell red is the engine's, exit 1, where no
    # comparator moved, where the arm is not the one after it, where the
    # comparator moved at another rung, and where the sitting recorded no
    # order; a later phase of the same arm is never withheld; and a
    # pairing with nothing left judged is no verdict.
    ld = ("load", "supdb", 10000, "ops_per_s")
    ld2 = ("load", "supdb-b", 10000, "ops_per_s")
    rd2 = ("read", "supdb-b", 10000, "reads_per_s")
    ctl_far = ("read", "lmdb", 30000, "reads_per_s")
    wb = {cell: 1000.0, ctl: 500.0, ld: 1000.0, ld2: 1000.0, rd2: 1000.0}
    def wh(ctl_x=1.0, ld_x=1.0, cell_x=1.0, ld2_x=1.0):
        return lambda r: {cell: 1000.0 * cell_x * jit(r), ctl: 500.0 * ctl_x * jit(r), ld: 1000.0 * ld_x * jit(r),
                          ld2: 1000.0 * ld2_x * jit(r), rd2: 1000.0 * jit(r)}
    o = ["lmdb", "supdb", "supdb-b"]
    said = said_by(read, row_sittings(wb, wh(ctl_x=0.5, ld_x=0.6), order=o))
    assert "withheld, its load after lmdb's pass" in said and "1 engine cells withheld" in said, said
    assert "0 worse" in said and "; 1 withheld" in said and "no control of this pairing" in said, said
    assert quiet(read, row_sittings(wb, wh(ctl_x=0.5, ld_x=0.6), order=o)) == 0
    # ... and round the order's end: the first arm follows the last.
    assert quiet(read, row_sittings(wb, wh(ctl_x=0.5, ld_x=0.6), order=["supdb", "supdb-b", "lmdb"])) == 0
    for h, kw in (
        (wh(ld_x=0.6), {"order": o}),
        (wh(ctl_x=0.5, ld2_x=0.6), {"order": o}),
        (wh(ctl_x=0.5, cell_x=0.6), {"order": o}),
        (wh(ctl_x=0.5, ld_x=0.6), {}),
        (wh(ctl_x=0.5, ld_x=0.6), {"order": ["lmdb", "supdb-b", "supdb"]}),
    ):
        said = said_by(read, row_sittings(wb, h, **kw))
        assert "WORSE" in said and "1 worse" in said, said
        assert quiet(read, row_sittings(wb, h, **kw)) == EXIT_WORSE, kw
    assert "recorded no order" in said_by(read, row_sittings(wb, wh(ctl_x=0.5, ld_x=0.6)))
    far_b = {**wb, ctl_far: 500.0}
    far_h = lambda r: {**wh(ld_x=0.6)(r), ctl_far: 250.0 * jit(r)}
    assert quiet(read, row_sittings(far_b, far_h, order=o)) == EXIT_WORSE
    only = {ctl: 500.0, ld: 1000.0}
    only_h = lambda r: {ctl: 250.0 * jit(r), ld: 600.0 * jit(r)}
    said = said_by(read, row_sittings(only, only_h, order=["lmdb", "supdb"]))
    assert "not judged to a tenth" in said and "1 withheld" in said, said
    assert quiet(read, row_sittings(only, only_h, order=["lmdb", "supdb"])) == EXIT_ERROR
    # The order a `run` was given with no plan is its --arms.
    d = row_sittings(wb, wh(ctl_x=0.5, ld_x=0.6), plan=False)
    for x in d:
        t = open(os.path.join(x, "sitting.txt")).read().replace("run --scale quick", "run --scale quick --arms lmdb,supdb,supdb-b")
        open(os.path.join(x, "sitting.txt"), "w").write(t)
    assert quiet(read, d) == 0

    # One suite in both builds: a comparator is one code, so its lean is
    # the sitting's, and an engine cell of its pass, rung and direction
    # below one no further than the lowest such lean is leaned: printed
    # with the comparator's cell, counted apart, judged neither way. Past
    # the lean it is worse; and a lean in another pass, at another rung,
    # of the other direction, a floor's, or one above one holds nothing.
    # Under two suites no lean is taken, and the comparator's move
    # withholds the load after it instead, which one suite does not.
    lat = ("read", "supdb", 10000, "p99_us")
    ctl_lat = ("read", "lmdb", 10000, "p99_us")
    ctl_scan = ("scan", "lmdb", 10000, "entries_per_s")
    flo = ("read", "floor", 10000, "reads_per_s")
    ctl2 = ("read", "rocksdb", 10000, "reads_per_s")
    lb = {cell: 1000.0, rd2: 1000.0, ctl: 500.0, ctl_far: 500.0, ctl_scan: 500.0, ctl_lat: 10.0, lat: 10.0,
          flo: 9.0, ctl2: 400.0}
    def lh(cell_x=1.0, ctl_x=1.0, far_x=1.0, scan_x=1.0, lat_x=1.0, flo_x=1.0, ctl2_x=1.0):
        return lambda r: {cell: 1000.0 * cell_x * jit(r), rd2: 1000.0 * jit(r), ctl: 500.0 * ctl_x * jit(r),
                          ctl2: 400.0 * ctl2_x * jit(r),
                          ctl_far: 500.0 * far_x * jit(r), ctl_scan: 500.0 * scan_x * jit(r),
                          ctl_lat: 10.0 * lat_x / jit(r), lat: 10.0 / jit(r), flo: 9.0 * flo_x * jit(r)}
    leans = row_sittings(lb, lh(cell_x=0.97, ctl_x=0.96))
    said = said_by(read, leans, None, False, "same")
    assert quiet(read, leans, None, False, "same") == 0, said
    assert "leaned, no further than lmdb's read reads_per_s at 0.960x in its pass" in said, said
    assert "1 engine cells below one no further than the lean" in said and "; 1 within their pass's lean" in said, said
    assert "one suite in both builds" in said and "0 worse" in said, said
    said = said_by(read, leans)
    assert quiet(read, leans) == EXIT_WORSE and "two suites, one a build" in said and "leaned" not in said, said
    # The lowest lean of the pass's comparators, whichever arm has it.
    for kw, by in (({"ctl_x": 0.96, "ctl2_x": 0.99}, "lmdb's"), ({"ctl_x": 0.99, "ctl2_x": 0.96}, "rocksdb's")):
        said = said_by(read, row_sittings(lb, lh(cell_x=0.97, **kw)), None, False, "same")
        assert f"no further than {by} read reads_per_s at 0.960x" in said and "0 worse" in said, said
    for h in (lh(cell_x=0.90, ctl_x=0.96), lh(cell_x=0.97, scan_x=0.96), lh(cell_x=0.97, far_x=0.96),
              lh(cell_x=0.97, lat_x=1 / 0.96), lh(cell_x=0.97, flo_x=0.96), lh(cell_x=0.97, ctl_x=1.03)):
        said = said_by(read, row_sittings(lb, h), None, False, "same")
        assert quiet(read, row_sittings(lb, h), None, False, "same") == EXIT_WORSE, said
        assert "1 worse" in said and "leaned" not in said, said
    # A comparator read in other sittings, a slice of its own on another
    # machine, holds nothing: its lean was that machine's.
    eng_only = row_sittings({cell: 1000.0, rd2: 1000.0}, lambda r: {cell: 970.0 * jit(r), rd2: 1000.0 * jit(r)})
    comp_only = row_sittings({ctl: 500.0}, lambda r: {ctl: 480.0 * jit(r)})
    said = said_by(read, eng_only + comp_only, None, False, "same")
    assert quiet(read, eng_only + comp_only, None, False, "same") == EXIT_WORSE and "leaned" not in said, said
    # A latency is held to the comparators' latencies of its pass.
    lat_h = lambda r: {**lh(lat_x=1 / 0.96)(r), lat: 10.0 / 0.97 / jit(r)}
    assert quiet(read, row_sittings(lb, lat_h), None, False, "same") == 0
    assert quiet(read, row_sittings(lb, lat_h)) == EXIT_WORSE
    said = said_by(read, row_sittings(wb, wh(ctl_x=0.5, ld_x=0.6), order=o), None, False, "same")
    assert "withheld" not in said and "1 worse" in said, said

    # Against the plan the sitting recorded, a row without the arm is not
    # the plan, in either build.
    said = said_by(read, row_sittings(both, {ctl: 500.0}))
    assert "is not the plan" in said, said
    # A cell only the head measured is new: printed, judged by nothing.
    new = ("multi", "supdb", 10000, "ops_per_s")
    said = said_by(read, row_sittings(both, lambda r: {**head(r), new: 7.0}, plan=False))
    assert "1 cells new, with no base to pair it with" in said and "multi ops_per_s" in said, said
    assert quiet(read, row_sittings(both, lambda r: {**head(r), new: 7.0}, plan=False)) == 0
    # A quantity declared removed, with its reason, may leave the head; one
    # declared and still measured is no removal; one with no reason is no
    # declaration.
    gone = ("load", "supdb", 10000, "commit_p50_us")
    decl = os.path.join(tempfile.mkdtemp(), "removed.txt")
    open(decl, "w").write("# the quantities a change removes\nload commit_p50_us  # folded into the p99\n")
    with_gone = {**both, gone: 3.0}
    assert quiet(read, row_sittings(with_gone, head, plan=False)) == EXIT_ERROR
    assert quiet(read, row_sittings(with_gone, head, plan=False), decl) == 0
    assert "still measured by the head: load commit_p50_us" in said_by(
        read, row_sittings(with_gone, lambda r: {**head(r), gone: 3.0}, plan=False), decl)
    open(decl, "w").write("load commit_p50_us\n")
    assert "with no reason" in said_by(read, row_sittings(with_gone, head, plan=False), decl)
    # A pass the bound killed, and a cold cell refused in every round, are
    # no verdict; a cold cell refused in some rounds is.
    killed = {"killed": [{"arm": "supdb", "size": 10000, "rep": 1}]}
    assert "killed" in said_by(read, row_sittings(both, head, extra=killed))
    refuse = {"cold_refused": [{"arm": "supdb", "size": 10000, "rep": 1}]}
    assert "refused in every round" in said_by(read, row_sittings(both, head, extra=refuse))
    assert quiet(read, row_sittings(both, head, extra=lambda r: refuse if r % 2 else {})) == 0
    # An `ab` table with a phase of no operation is refused the same way.
    idle = sittings(1.0, 0.01)
    path = os.path.join(idle[1], "5-head.out")
    text = open(path).read().replace("read p99_us", "read ops    0.0000   500.0000   1.0x 0/1 1.000\nread p99_us", 1)
    open(path, "w").write(text)
    said = said_by(read, idle)
    assert "table holds a phase that did no operation: read ops of supdb at 10000" in said, said
    # A phase that did no operation in a round, in either build, is no
    # verdict, as a kill: its rate reads as a measurement of one that did.
    # So is a load whose count of bytes read none. A count of work in
    # flight that read zero was measured (above).
    ops = ("read", "supdb", 10000, "ops_3t")
    for b, h in (({**both, ops: 10000.0}, lambda r: {**head(r), ops: 0.0 if r == 4 else 10000.0}),
                 (lambda r: {**both, ops: 0.0 if r == 2 else 10000.0}, lambda r: {**head(r), ops: 10000.0})):
        said = said_by(read, row_sittings(b, h, plan=False))
        assert "holds a phase that did no operation: read ops_3t of supdb at 10000" in said, said
        assert quiet(read, row_sittings(b, h, plan=False)) == EXIT_ERROR
    assert quiet(read, row_sittings({**both, ops: 10000.0}, lambda r: {**head(r), ops: 9000.0}, plan=False)) == 0
    for q in BYTE_COUNTS:
        dev = ("load", "lmdb", 10000, q)
        said = said_by(read, row_sittings({**both, dev: 1.2}, lambda r: {**head(r), dev: 0.0 if r == 1 else 1.2}, plan=False))
        assert f"holds a load whose bytes read none: load {q} of lmdb at 10000" in said, said
    rest = ("load", "lmdb", 10000, "fs_bytes_per_byte")
    assert quiet(read, row_sittings({**both, rest: -0.1}, lambda r: {**head(r), rest: -0.1}, plan=False)) == 0
    assert is_ops("ops") and is_ops("ops_lag100pct") and is_ops("ops_upd100pct") and not is_ops("ops_per_s") and not is_ops("ops_div")
    # A cell both builds measured but never in one round, or in fewer
    # rounds than recorded, is no verdict: it would be read on none, or on
    # fewer, in silence.
    scan = ("scan", "supdb", 10000, "scan_per_s")
    alt_b = lambda r: {**both, scan: 2000.0 if r % 2 else [None]}
    alt_h = lambda r: {**head(r), scan: [None] if r % 2 else 1000.0}
    said = said_by(read, row_sittings(alt_b, alt_h, plan=False))
    assert "have a ratio in fewer rounds" in said and "scan scan_per_s" in said, said
    few_h = lambda r: {**head(r), scan: 1000.0 if r > 2 else [None]}
    assert quiet(read, row_sittings({**both, scan: 2000.0}, few_h, plan=False)) == EXIT_ERROR
    # A cold cell a row refused in a round has no ratio there, and the row
    # says why; one missing with no refusal recorded is short.
    cold = ("read-cold", "supdb", 10000, "reads_per_s")
    cold_h = lambda r: {**head(r), cold: [None] if r == 3 else 900.0}
    refused3 = lambda r: {"cold_refused": [{"arm": "supdb", "size": 10000, "rep": 1}]} if r == 3 else {}
    assert quiet(read, row_sittings({**both, cold: 900.0}, cold_h, plan=False, extra=refused3)) == 0
    said = said_by(read, row_sittings({**both, cold: 900.0}, cold_h, plan=False, extra=refused3))
    assert "read-cold reads_per_s" in said and "base 0, head 2 of 20" in said, said
    assert quiet(read, row_sittings({**both, cold: 900.0}, cold_h, plan=False)) == EXIT_ERROR
    # Anything that is not a verdict is exit 2 in words, never the 1 of a
    # traceback, which is the code of a cell worse: a measurement with no
    # arm, a plan that is not ARM:SIZE, and `widths` over no engine cell.
    noarm = row_sittings(both, head, plan=False,
                         text=lambda n, r: json.dumps({"measurements": [{"workload": "read", "size": 1, "quantity": "reads_per_s", "samples": [1.0]}]}) if (n, r) == ("head", 1) else None)
    assert quiet(entry, ["alternate.py", "read", "--suites", "differ"] + noarm) == EXIT_ERROR
    badplan = row_sittings(both, head)
    text = open(os.path.join(badplan[0], "sitting.txt")).read().replace("plan ", "plan supdb ", 1)
    open(os.path.join(badplan[0], "sitting.txt"), "w").write(text)
    assert quiet(entry, ["alternate.py", "read", "--suites", "differ"] + badplan) == EXIT_ERROR
    nofam = row_sittings({ctl: 500.0}, {ctl: 500.0}, plan=False)
    assert quiet(entry, ["alternate.py", "widths"] + nofam) == EXIT_ERROR
    # A row cut mid-line, a row with no measurements and a row that names
    # one cell twice are each no verdict, with words, never a traceback.
    for text, words in (
        (lambda n, r: '{"measurements": [{"workl' if (n, r) == ("head", 3) else None, "is no whole row"),
        (lambda n, r: '{"sha": "s"}' if (n, r) == ("base", 2) else None, "holds no measurements"),
        (lambda n, r: json.dumps({"measurements": [
            {"workload": "read", "arm": "supdb", "size": 10000, "quantity": "reads_per_s", "samples": [1.0]}] * 2})
            if (n, r) == ("head", 1) else None, "twice"),
    ):
        said = said_by(read, row_sittings(both, head, plan=False, text=text))
        assert words in said and "Traceback" not in said, said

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
    # The same build under another content: a pairing is of two binaries.
    twin = os.path.join(work, "twin.sh")
    open(twin, "w").write(open(stub).read().replace('"$0.$STUB_WHO"', '"${0%twin.sh}stub.sh.$STUB_WHO"') + "# the head\n")
    os.chmod(twin, 0o755)
    # The sitting records each binary's content and its arguments.
    out = tempfile.mkdtemp()
    assert quiet(run, stub, stub, out, "base", 1, [], ["ab"]) == 0
    assert f"head_sha256 {digest(stub)}" in open(os.path.join(out, "sitting.txt")).read()
    # Arguments for the head alone reach the head and not the base, and
    # are on the sitting's record.
    argv_stub = os.path.join(work, "argv.sh")
    open(argv_stub, "w").write(open(stub).read().replace(
        'v=$(cat', 'echo "$*" >> "$0.argv"\nv=$(cat').replace('"$0.$STUB_WHO"', '"${0%argv.sh}stub.sh.$STUB_WHO"'))
    os.chmod(argv_stub, 0o755)
    argv_head = os.path.join(work, "argvhead.sh")
    open(argv_head, "w").write(open(argv_stub).read().replace("${0%argv.sh}", "${0%argvhead.sh}") + "# the head\n")
    os.chmod(argv_head, 0o755)
    with_args = tempfile.mkdtemp()
    assert quiet(entry, ["alternate.py", "run", argv_stub, argv_head, with_args, "--rounds", "1",
                         "--head-args", "--without multi,beside", "--", "ab", "--size", "10000"]) == 0
    assert open(argv_stub + ".argv").read() == "ab --size 10000\n", open(argv_stub + ".argv").read()
    assert open(argv_head + ".argv").read() == "ab --size 10000 --without multi,beside\n"
    assert "\nhead_args --without multi,beside\n" in open(os.path.join(with_args, "sitting.txt")).read()
    # ... and the order its plan gives the arms, as the file has them.
    pf = os.path.join(work, "plan.txt")
    open(pf, "w").write("supdb-z 10\nlmdb 10\nsupdb-z 30\nsupdb-a 10\n")
    planned = tempfile.mkdtemp()
    assert quiet(entry, ["alternate.py", "run", stub, twin, planned, "--plan", pf, "--rounds", "1", "--", "ab"]) == 0
    assert "\norder supdb-z,lmdb,supdb-a\n" in open(os.path.join(planned, "sitting.txt")).read()
    assert quiet(run, stub, stub, out, "base", 9, [], ["ab"]) == 0
    assert len([f for f in os.listdir(out) if f.endswith("-head.out")]) == 9
    # A round already whole is kept: a sitting taken up again runs only
    # what it lacks.
    os.remove(os.path.join(out, "9-head.out"))
    stamp = os.path.getmtime(os.path.join(out, "8-head.out"))
    assert quiet(run, stub, stub, out, "base", 9, [], ["ab"]) == 0
    assert os.path.getmtime(os.path.join(out, "8-head.out")) == stamp
    assert os.path.exists(os.path.join(out, "9-head.out"))
    # A round of another pairing is not kept: a slower head run again on a
    # used OUT reads as the slower head, the rounds before removed and
    # counted, and so do other arguments.
    slow = os.path.join(work, "slow.sh")
    open(slow, "w").write(open(stub).read().replace('v=$(cat "$0.$STUB_WHO")', 'v=$(cat "$0.$STUB_WHO" | sed s/1000/800/)'))
    os.chmod(slow, 0o755)
    open(slow + ".x", "w").write("1000\n")
    other = tempfile.mkdtemp()
    for first in ("base", "head"):
        o = os.path.join(other, first)
        assert quiet(run, stub, stub, o, first, 9, [], ["ab"]) == 0
    # One binary paired with itself is no pairing: refused, by its digest,
    # unless the read is the red input's control (--itself), which in turn
    # refuses two binaries; `widths` asks neither.
    both_dirs = [os.path.join(other, f) for f in ("base", "head")]
    assert "paired one binary with itself" in said_by(read, both_dirs)
    assert quiet(read, both_dirs) == EXIT_ERROR
    assert quiet(read, both_dirs, None, True) == 0
    assert "a control, which claims a tenth of no cell" in said_by(read, both_dirs, None, True)
    # The control is not held to a tenth: one binary against itself whose
    # every cell the rounds leave unresolved passes as a control, where
    # two builds read so are not judged; and a cell worse fails it still.
    wide = sittings(1.0, 0.2)
    for d in wide:
        open(os.path.join(d, "sitting.txt"), "a").write("base_sha256 aa\nhead_sha256 aa\n")
    assert quiet(read, wide, None, True) == 0
    assert quiet(read, wide) == EXIT_ERROR
    worse = sittings(0.85, 0.01)
    for d in worse:
        open(os.path.join(d, "sitting.txt"), "a").write("base_sha256 aa\nhead_sha256 aa\n")
    assert quiet(read, worse, None, True) == EXIT_WORSE
    assert quiet(entry, ["alternate.py", "read", "--itself"] + both_dirs) == 0
    assert quiet(widths, both_dirs) == 0
    for first in ("base", "head"):
        assert quiet(run, stub, twin, os.path.join(other, first), first, 9, [], ["ab"]) == 0
    assert quiet(read, both_dirs) == 0
    assert "paired two binaries" in said_by(read, both_dirs, None, True)
    # Two builds of one engine, the suite moved between them, are the red
    # input's other control (--control): two binaries, no cell worse, and
    # a tenth of no cell; one binary is refused there, and a cell worse
    # fails it still.
    assert quiet(read, both_dirs, None, False, "same", True) == 0
    assert "two builds of one engine: a control" in said_by(read, both_dirs, None, False, "same", True)
    assert quiet(entry, ["alternate.py", "read", "--control", "--suites", "same"] + both_dirs) == 0
    assert quiet(read, wide, None, False, "same", True) == EXIT_ERROR
    assert "paired one binary with itself" in said_by(read, wide, None, False, "same", True)
    wide2 = sittings(1.0, 0.2)
    assert quiet(read, wide2, None, False, "same", True) == 0
    assert quiet(read, sittings(0.85, 0.01), None, False, "same", True) == EXIT_WORSE
    # The read says what the builds carry, or is no verdict: no --suites,
    # a word it has none for, and one binary that is two controls.
    said = said_by(entry, ["alternate.py", "read"] + both_dirs)
    assert "read needs --suites same|differ" in said, said
    assert quiet(entry, ["alternate.py", "read"] + both_dirs) == EXIT_ERROR
    assert quiet(entry, ["alternate.py", "read", "--suites", "one"] + both_dirs) == EXIT_ERROR
    assert "not 'one'" in said_by(read, both_dirs, None, False, "one")
    assert quiet(entry, ["alternate.py", "read", "--itself", "--control"] + both_dirs) == EXIT_ERROR
    assert quiet(entry, ["alternate.py", "read", "--suites", "differ"] + both_dirs) == 0
    assert "held 9 rounds of another pairing; removed" in said_by(
        run, stub, slow, os.path.join(other, "base"), "base", 9, [], ["ab"])
    assert quiet(run, stub, slow, os.path.join(other, "head"), "head", 9, [], ["ab"]) == 0
    assert quiet(read, [os.path.join(other, f) for f in ("base", "head")]) == EXIT_WORSE
    assert "removed" in said_by(run, stub, slow, os.path.join(other, "head"), "head", 9, [], ["ab", "--size", "30000"])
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
        'printf \'{"sha": "abc", "resumptions": ["c"], "measurements": [\'"\n"\'{"workload": "read", "arm": "supdb", "size": 10000, "quantity": "reads_per_s", "samples": [%s]},\'"\n"\'{"workload": "read", "arm": "lmdb", "size": 30000, "quantity": "p99_us", "samples": [3.0, 5.0, 4.0]},\'"\n"\'{"workload": "load", "arm": "supdb", "size": 10000, "quantity": "device_bytes_per_byte", "samples": [2.0]},\'"\n"\'{"workload": "mem-floor", "arm": "floor", "size": null, "quantity": "ops_per_s", "samples": [9.0]}]}\' "$r" > "$out/quick/row.json"\n'
        '[ "$(cat "$0.fail" 2>/dev/null)" = 1 ] && exit 1\n'
        "exit 0\n"
    )
    os.chmod(rowstub, 0o755)
    open(rowstub + ".rate", "w").write("1000\n")
    rowtwin = os.path.join(work, "rowtwin.sh")
    open(rowtwin, "w").write(open(rowstub).read().replace('"$0.rate"', '"${0%rowtwin.sh}row.sh.rate"').replace('"$0.fail"', '"${0%rowtwin.sh}row.sh.fail"') + "# the head\n")
    os.chmod(rowtwin, 0o755)
    dirs = []
    for first in ("base", "head"):
        d = tempfile.mkdtemp()
        assert quiet(run, rowstub, rowtwin, d, first, 8, [], ["run", "--scale", "quick", "--reps", "1"]) == 0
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
    drift = tempfile.mkdtemp()
    assert quiet(rows, "head", drift, dirs) == 0
    written = glob.glob(os.path.join(drift, "quick", "*.json"))
    assert len(written) == 1, written
    merged = json.load(open(written[0]))
    by = {(m["arm"], m["quantity"]): m["samples"] for m in merged["measurements"]}
    assert by[("supdb", "reads_per_s")] == [1000.0] * 16, by
    assert by[("lmdb", "p99_us")] == [3.0, 5.0, 4.0] * 16
    assert len(merged["measurements"]) == 4
    assert merged["resumptions"] == ["c"] * 16
    assert quiet(rows, "head", tempfile.mkdtemp(), [tempfile.mkdtemp()]) == EXIT_ERROR
    # A row a machine: rounds from two machines are two rows, each of its
    # own machine, and two commits are no row.
    other = glob.glob(os.path.join(dirs[1], "3-head.row", "*", "*.json"))[0]
    text = open(other).read()
    open(other, "w").write(text.replace('"sha": "abc"', '"sha": "abc", "machine": {"cpu_model": "other"}, "utc": "20261208T010101Z"'))
    drift = tempfile.mkdtemp()
    assert quiet(rows, "head", drift, dirs) == 0
    two = sorted(glob.glob(os.path.join(drift, "quick", "*.json")))
    assert len(two) == 2, two
    one = [json.load(open(f)) for f in two]
    assert sorted(len(r["measurements"][0]["samples"]) for r in one) == [1, 15], one
    open(other, "w").write(text.replace('"abc"', '"abd"'))
    assert quiet(rows, "head", tempfile.mkdtemp(), dirs) == EXIT_ERROR
    # Two commits are no row whatever their machines.
    open(other, "w").write(text.replace('"sha": "abc"', '"sha": "abd", "machine": {"cpu_model": "other"}'))
    assert "rows of two commits" in said_by(rows, "head", tempfile.mkdtemp(), dirs)
    # The fewest rounds for the engine cells of a row: here the row's one
    # cell with a direction of an engine arm, so a family of one.
    assert least(os.path.join(dirs[0], "1-head.row")) == least_rounds(1 - ALPHA / 1) == 3
    # A row of eight engine cells: their family's level, not one cell's.
    eight = tempfile.mkdtemp() + "/1-head.row"
    os.makedirs(os.path.join(eight, "quick"))
    json.dump({"measurements": [
        {"workload": "read", "arm": "supdb", "size": 10000 * (i + 1), "quantity": "reads_per_s", "samples": [1.0]}
        for i in range(8)]}, open(os.path.join(eight, "quick", "r.json"), "w"))
    assert least(eight) == least_rounds(1 - ALPHA / 8) == 5
    try:
        least(tempfile.mkdtemp() + ".row")
        raise AssertionError("an empty directory gave a count")
    except Refused:
        pass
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
        removed, itself, control, suites = None, False, False, None
        while rest[:1] in (["--removed"], ["--itself"], ["--control"], ["--suites"]):
            if rest[0] == "--itself":
                itself, rest = True, rest[1:]
            elif rest[0] == "--control":
                control, rest = True, rest[1:]
            elif len(rest) >= 2 and rest[0] == "--suites":
                suites, rest = rest[1], rest[2:]
            elif len(rest) >= 2:
                removed, rest = rest[1], rest[2:]
            else:
                break
        # One binary carries one suite. Two builds say which they carry:
        # a read that guessed would hold the engine to a control it does
        # not know is one.
        if itself:
            suites = suites or "same"
        if suites is None:
            print("alternate: read needs --suites same|differ: whether the two builds carry one suite", file=sys.stderr)
            return EXIT_ERROR
        if itself and control:
            print("alternate: --itself is one binary and --control two: not both", file=sys.stderr)
            return EXIT_ERROR
        return read(rest, removed, itself, suites, control)
    if argv[1:2] == ["least"] and len(argv) == 3:
        try:
            print(least(argv[2]))
            return 0
        except Refused as e:
            print(f"alternate: {e}", file=sys.stderr)
            return EXIT_ERROR
    if argv[1:2] == ["widths"] and len(argv) >= 3:
        return widths(argv[2:])
    if argv[1:2] == ["rows"] and len(argv) >= 5 and argv[2] in ("base", "head"):
        return rows(argv[2], argv[3], argv[4:])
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
        plan = order = None
        if "--plan" in rest:
            with open(opt("--plan", "")) as f:
                pairs = [(a, int(z)) for a, z in (l.split() for l in f if l.strip())]
            plan = set(pairs)
            order = list(dict.fromkeys(a for a, _ in pairs))
        return run(base, headbin, out, first, int(opt("--rounds", "12")), sets, process, plan, order,
                   opt("--head-args", "").split())
    print(__doc__, file=sys.stderr)
    return EXIT_ERROR


def entry(argv):
    """`main`, with anything that is not a verdict made exit 2 in words: a
    traceback's exit is 1, which is the code of a cell worse."""
    try:
        return main(argv)
    except Refused as e:
        print(f"alternate: {e}", file=sys.stderr)
        return EXIT_ERROR
    except Exception as e:  # noqa: BLE001 -- every failure is a check that did not run
        import traceback

        traceback.print_exc()
        print(f"alternate: did not run: {type(e).__name__}: {e}", file=sys.stderr)
        return EXIT_ERROR


if __name__ == "__main__":
    sys.exit(entry(sys.argv))
