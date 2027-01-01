#!/usr/bin/env python3
"""The rows the pages are counted from, each one call, on a machine of its own.

    python3 -I scripts/final_rows.py --machine            # what this machine is
    python3 -I scripts/final_rows.py --list               # the rows
    python3 -I scripts/final_rows.py ROW --cpu 'MODEL'    # take one, or say how it stands

The call that takes a row is the call that asks about it: the first starts
it detached, and the same call again says that it runs, takes it up from its
last whole round where a restart cut it, or gives its verdict. So a session
makes one call, again and again, and starts nothing twice.

A row is taken whole on one machine, and no figure is a ratio between two
rows. Two rows of one name, one over random ids (`-ids`), are read beside
each other for what a key's shape changes, and the rows under a limit are drawn
in one figure, so each such set is taken on one model of processor
(`together`, which `--list` prints): `--cpu` is that model as `--machine`
prints it, the one given for the whole set, and a machine of another is refused, as is a tree with uncommitted
changes, a compiler that is not `rust-toolchain.toml`'s and a machine busy
with something else. So is a disk mounted to flush nothing at a sync
(`nobarrier`): no commit there is durable, and each looks cheaper than it is to
a store that is. A disk too small for a rung ends the run, whose log says what
it needs.

A row is the figures of the engine at its commit. Whether that engine got
slower is `perf`'s to say (`scripts/check.sh perf`), which `main.yml` runs at
the same commit against the last one the main tier passed at.

The `long-` rows are sittings of `bench long`, a workload each. A run its
limit killed is a line of one, and no gate reads them.

Exit codes: 0 the row stands and is in `runs/`, to be committed; 75 it runs,
call again; 1 the row is red, with why, and is not in `runs/`: it is handed
back and not taken again until it passes; 2 refused, nothing started.

    python3 scripts/final_rows.py --self-test
"""
import contextlib
import io
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.dirname(os.path.realpath(__file__)))
GIB = 1 << 30
RUNS, RED, REFUSED = 75, 1, 2
# The rows of a class behind a cell before it is judged (`gate::WINDOW`).
WINDOW = 10
# The least a pass lasts, in seconds (`run::MIN_PASS_SECS`).
MINIMUM = 0.1


class Row:
    """A row: the memory limit or none, the rungs, which arms of the roster,
    and the options besides."""

    def __init__(self, bottom, top, limit=None, arms="all", extra=(), first=False, scale="full"):
        self.bottom, self.top, self.limit, self.arms = bottom, top, limit, arms
        self.extra, self.first = list(extra), first
        self.scale = "ooc" if limit else scale

    def ids(self):
        r = Row(self.bottom, self.top, self.limit, self.arms, self.extra, self.first, self.scale)
        r.extra += ["--keys", "ids"]
        return r

    def options(self, arms):
        o = ["--top", str(self.top)]
        if self.bottom:
            o += ["--bottom", str(self.bottom)]
        if arms:
            o += ["--arms", ",".join(arms)]
        return o + self.extra

    def pass_limit(self):
        """The seconds a mix of the row may run for, where it was asked for."""
        limit = self.asked("--pass-limit")
        return float(limit) if limit else None

    def asked(self, flag):
        """The value of one of the options besides, None where it is not one."""
        return self.extra[self.extra.index(flag) + 1] if flag in self.extra else None


class Long:
    """A sitting of `bench long`: one workload, in memory or under a quarter
    of its store. A run its limit killed is a line of it, and no gate reads it."""

    first, arms, scale = False, "all", "long"

    def __init__(self, workload, quarter=False):
        self.workload, self.extra = workload, ["--quarter"] if quarter else []


LONG_ARMS, LONG_RUNS = 5, 3


def rows():
    """Every row by name. Each of the stores a machine is hours at is two rows,
    by what a commit survives: a cell is between two arms of one guarantee."""
    K, M = 1000, 1000 * 1000
    stores = {
        "memory-to-1m": (None, M),
        "memory-3m": (3 * M, 3 * M),
        "limit-1gib-3m": (3 * M, 3 * M, GIB),
        "limit-1gib-10m": (10 * M, 10 * M, GIB),
        "limit-1.25gib-3m": (3 * M, 3 * M, GIB * 5 // 4),
        "limit-1.25gib-10m": (10 * M, 10 * M, GIB * 5 // 4),
    }
    halves = "durable", "others"
    pairs = {f"{n}-{h}": Row(*of, arms=h) for n, of in stores.items() for h in halves}
    all_ = dict(pairs)
    all_.update({n + "-ids": r.ids() for n, r in pairs.items()})
    all_["held-out"] = Row(None, 300 * K, extra=["--release"], scale="quick")
    all_["first-version"] = Row(
        None, 300 * K, extra=["--pass-limit", "5"], first=True, scale="quick"
    )
    for w in ("mix100s-A", "mix100s-E", "updates-uniform", "ycsb1-A"):
        all_[f"long-{w}"] = Long(w)
        all_[f"long-{w}-quarter"] = Long(w, quarter=True)
    # Past its limit alone does the store have a layout to choose.
    all_["long-moves"] = Long("moves", quarter=True)
    return all_


def together(name):
    """The rows that share a model of processor with one, itself among them: a
    row and its twin over ids, and every row under a limit, since the figure
    of bounded reads is of one class of machine."""
    if name.startswith("limit-"):
        return [n for n in rows() if n.startswith("limit-")]
    twin = name.removesuffix("-ids")
    return [n for n in rows() if n in (twin, twin + "-ids")]


def durable(arm):
    """Whether an arm's commits are synced, by its name; the finished row
    says it of itself, and is held to this (`wrong`)."""
    return not re.search(r"-nosync|^supdb-(ingest|held)|^supdb-v0held|^faster", arm)


def arms_of(row, roster):
    """The arms of a row, none for the binary's own roster."""
    if row.arms == "all":
        return roster + ["supdb-v0", "supdb-v0held"] if row.first else []
    return [a for a in roster if durable(a) == (row.arms == "durable")]


def command(row, arms, bench, out, ledger):
    """What takes a row, or takes it up from its ledger."""
    if isinstance(row, Long):
        at = ["--row", ledger] if ledger else ["--out", out]
        return [bench, "long", "--workloads", row.workload] + row.extra + at
    run = ["sh", "scripts/ooc.sh", str(row.limit)] if row.limit else [bench, "run"]
    if ledger:
        return run + ["--resume", ledger]
    if not row.limit:
        run += ["--scale", row.scale]
    return run + row.options(arms) + ["--out", out]


def unflushed(path, mounts):
    """The mount a path is on (`/proc/mounts`) where a sync there asks the
    device for no flush of its cache, None where it asks for one."""
    on = None
    for point, options in (line.split()[1:4:2] for line in mounts.splitlines()):
        # The last a path is under is the one it is on: it hides what was there.
        if (path + "/").startswith(point.rstrip("/") + "/"):
            on = point, options.split(",")
    return on[0] if on and {"nobarrier", "barrier=0"} & set(on[1]) else None


def unflushed_here(path):
    with open("/proc/mounts") as f:
        return unflushed(os.path.realpath(path), f.read())


def refusals(model, asked, stamp, head, dirty, pinned, busy, says, bare):
    """Why a row is not started here; empty where it may be."""
    no = []
    if bare:
        no.append(f"{bare} is mounted to flush nothing at a sync (`nobarrier`). As root: mount -o remount,barrier=1 {bare}")
    if model != asked:
        no.append(f"this machine's processor is {model!r}, and the row is of {asked!r}")
    if dirty:
        no.append("the tree has uncommitted changes")
    if not stamp.startswith(head) or stamp.split(" ")[0].endswith("-dirty"):
        no.append(f"the binary is of {stamp.split(' ')[0]}, and the tree of {head}")
    if f" rustc {pinned} " not in stamp:
        no.append(f"the binary was not built by the pinned rustc {pinned}: {stamp[:80]}")
    if not says:
        no.append("the tree's rows do not say that their build has the RocksDB that keeps its memtable")
    if busy:
        no.append("the machine is not idle: " + "; ".join(busy))
    return no


# What each pass of a plan (`bench run --print-plan`) writes for an arm at a
# rung, by the workload's name in the row; a pass of several threads writes
# rates of its own under the name of the one of one.
MIXES = "ABCDF"
WRITES = {
    "load": ["load", "load-shuffled"],
    "read": ["read", "read-latency"],
    "read-threaded": ["read on threads"],
    "scan": ["scan"],
    "scan-threaded": ["scan on threads"],
    "mixes": [f"mix100-{x}" for x in MIXES + "E"],
    "scan-mixed": ["scan-mixed"],
    "mixes-scrambled": [f"mix100s-{x}" for x in MIXES + "E"],
    "read-cold": ["read-cold"],
    "lag": ["scan-lag", "lag-burst"],
    "recover": ["recover", "recover-shuffled"],
    "threads-held": [f"threads-{x}{u}" for x in ("A", "RMW") for u in ("", "-uniform")],
    "beside": ["beside-rewrite"],
    "beside-paced": ["beside-10k", "beside-30k", "beside-100k"],
    "multi": ["multi", "multi-latency", "multi-append"],
    "load-put": ["load-put"],
    "ycsb": [f"ycsb1-{x}" for x in MIXES + "E"],
    "read-absent": ["read-absent"],
    "memory": ["memory"],
    "heldout": ["heldout", "heldout-latency", "heldout-append"],
}


# What no arm is held to the reps of: a rep may leave a snapshot's hold out,
# and a run's own record is of no pass.
NO_PASS = "snapshot-hold", "bound-start"


def written(arm, passes, limit):
    """The workloads the passes of a plan write for an arm: FASTER and
    RocksDB's PlainTable scan nothing, FASTER opens nothing after a crash and
    takes one shape of value, and the pass it alone is held against is of the
    two arms of its guarantee. Under a limit no read is dropped to be cold."""
    out = {w for p in passes for w in WRITES[p]}
    faster = arm.startswith("faster")
    if faster or arm == "rocksdb-plain":
        out -= {w for w in out if w.startswith("scan") and w != "scan-lag" or re.match(r"(mix100s?|ycsb1)-E", w)}
    if faster:
        out -= {w for p in ("recover", "multi", "heldout") for w in WRITES[p]}
    elif arm != "supdb-heldpartinplace":
        out -= set(WRITES["threads-held"])
    return out - set(WRITES["read-cold"]) if limit else out


def short_of(found, arms, rungs, passes, limit):
    """Each arm and pass a row holds fewer reps of than it was asked for, by
    the most samples of any cell of a workload, since some take a rep in
    fewer. An arm killed at a rung is the gate's to fail, and a memory pass
    killed there and a cold read refused are named in the row."""
    asked = (found.get("asked") or {}).get("reps")
    if not asked:
        return ["it does not say how many reps were asked for"]
    reps = {}
    for m in found["measurements"]:
        if not m.get("size") or m["arm"] == "floor":
            continue
        names = [m["workload"]]
        if names[0] in ("read", "scan") and re.search(r"_[2-9]\d*t$", m["quantity"]):
            names = [names[0] + " on threads"]
        at = m["arm"], m["size"], names[0]
        reps[at] = max(reps.get(at, 0), len(m["samples"]))
    # The first version's own arms run what they can, which no plan says: each
    # is held to what it holds at any rung.
    of = {a: written(a, passes, limit) for a in arms if not a.startswith("supdb-v0")}
    for a, _, w in reps:
        if a.startswith("supdb-v0") and w not in NO_PASS:
            of.setdefault(a, set()).add(w)
    dead = {(k["arm"], k["size"]) for k in found.get("killed", []) if not k.get("retaken")}
    said = {(k["arm"], k["size"], "memory") for k in found.get("memory_killed", [])}
    said |= {(k["arm"], k["size"], "read-cold") for k in found.get("cold_refused", [])}
    return [
        f"it has {reps.get((a, z, w), 0)} of {asked} reps of {w} of {a} at {z}"
        for a in arms
        for z in rungs
        if (a, z) not in dead
        for w in sorted(of.get(a, ()))
        if reps.get((a, z, w), 0) < asked and (a, z, w) not in said
    ]


def flushes_nothing(mount):
    """Whether a row's mount is one where a sync flushes nothing."""
    return bool({"nobarrier", "barrier=0"} & set(re.split("[ ,]", mount or "")))


def wrong(row, arms, rungs, passes, found):
    """What a finished row does not hold of what was asked of it."""
    mount = found["machine"].get("filesystem")
    if flushes_nothing(mount):
        return [f"its stores were on a disk that no sync flushed: {mount}"]
    if isinstance(row, Long):
        runs = {}
        for r in found["runs"]:
            runs.setdefault((r["workload"], r["arm"]), []).append(r["run"])
        out = {a for a, w, _ in found.get("left_out", [])}
        no = [f"{len(n)} runs of {a}" for (_, a), n in runs.items() if len(n) != LONG_RUNS]
        if {w for w, _ in runs} != {row.workload}:
            no.append(f"it is of {sorted({w for w, _ in runs})}")
        if len({a for _, a in runs} | out) != LONG_ARMS:
            no.append(f"it is of {len({a for _, a in runs} | out)} arms")
        if bool(found["machine"].get("mem_limit_bytes")) != bool(row.extra):
            no.append(f"its memory limit is {found['machine'].get('mem_limit_bytes')}")
        return no
    ms = found["measurements"]
    no = []
    # The machine's floors are of no store, and most have no size.
    sizes = {}
    for m in ms:
        if m.get("size") and m["arm"] != "floor":
            sizes.setdefault(m["arm"], set()).add(m["size"])
    for a, of in sizes.items():
        if of != set(rungs):
            no.append(f"its stores of {a} are of {sorted(of)} keys, and not of {rungs}")
    # A row says the keys and the values where they are not the suite's own.
    keys, value = found.get("keys") or "Numbered", found.get("value_size") or 100
    if keys != ("Ids" if row.asked("--keys") == "ids" else "Numbered"):
        no.append(f"its keys are {keys}")
    if value != int(row.asked("--value-size") or 100):
        no.append(f"its values are of {value} bytes")
    if ("--release" in row.extra) != any(m["workload"] == "heldout" for m in ms):
        no.append("its held-out workload is not as asked")
    held = {m["arm"]: m["guarantee"] for m in ms if m["arm"] != "floor"}
    missing = [a for a in arms if a not in held]
    if missing:
        no.append("it lacks " + ", ".join(missing))
    odd = [a for a, g in held.items() if (g == "durable") != durable(a)]
    if odd:
        no.append("its guarantee is not what the name says: " + ", ".join(odd))
    if (found["machine"].get("mem_limit_bytes") or None) != row.limit:
        no.append(f"its memory limit is {found['machine'].get('mem_limit_bytes')}")
    # Without it a row in memory is counted against the RocksDB that flushes.
    if not found.get("rocksdb_keeps"):
        no.append("it does not say that its build has the RocksDB that keeps its memtable")
    no += short_of(found, [a for a in arms if a not in missing], rungs, passes, row.limit)
    if found.get("pass_limit_secs") != row.pass_limit():
        no.append(f"its pass limit is {found.get('pass_limit_secs')}")
    return no


# How the gate's lines begin that say why a row's cells have no verdict.
NO_VERDICT = "not judged: ", "left out: ", "no verdict: "


def told(said):
    """The gate's last three lines, and those before them that say why a row's
    cells have no verdict."""
    lines = said.strip().splitlines()
    last = max(len(lines) - 3, 0)
    return [l for i, l in enumerate(lines) if i >= last or l.startswith(NO_VERDICT)]


def of_its_class(row, runs):
    """The most rows of the series that could judge a row on one machine: of
    its scale, limit and keys, on one model of processor, with their
    passes held to the plan's minimum, which a row says, or records seconds
    where it is from before rows said it (`gate::minimum`), and on a mount
    that says a sync there flushes, as a row of the plan is
    (`gate::flushed`). The gate's class is narrower, so this many or fewer."""
    count = {}
    of = os.path.join(runs, row.scale)
    for f in os.listdir(of) if os.path.isdir(of) else ():
        if not f.endswith(".json"):
            continue
        with open(os.path.join(of, f)) as at:
            r = json.load(at)
        keys = "Ids" if row.asked("--keys") == "ids" else "Numbered"
        secs = any(re.match(r"secs(_|$)", m["quantity"]) for m in r["measurements"])
        minimum = r.get("min_pass_secs", MINIMUM if secs else None)
        of_row = r["machine"].get("mem_limit_bytes") or None, r.get("keys") or "Numbered", minimum
        mount = r["machine"].get("filesystem") or ""
        flushes = " " in mount and not flushes_nothing(mount)
        if flushes and of_row == (row.limit, keys, MINIMUM):
            on = r["machine"].get("cpu_model"), r["machine"].get("cpus")
            count[on] = count.get(on, 0) + 1
    return max(count.values(), default=0)


def judged_by(row, runs):
    """What a finished row is judged by, and what of it by nobody."""
    if isinstance(row, Long):
        return "this script holds it to its runs, arms and limit; nobody judges its rates"
    whole = "this script and `bench gate` hold it to be whole; "
    if row.first:
        return whole + "nobody judges its cells, since it is no row of the series"
    n = of_its_class(row, runs)
    if n < WINDOW:
        return whole + f"nobody judges its cells: they want {WINDOW} rows of one class, and {n} at most stand"
    return whole + f"`bench gate` judges its cells where {WINDOW} rows of its machine's class stand"


def verdict(gate):
    """What `bench gate`'s exit says: whether the row stands, and in words."""
    return {
        0: (True, "bench gate passed it"),
        3: (True, "it is whole, and bench gate gave its cells no verdict, for the reason above"),
        4: (False, "bench gate says it is no whole measurement"),
        1: (False, "bench gate is red"),
    }.get(gate, (False, f"bench gate could not read it (exit {gate})"))


def out_of(cmd, **kw):
    r = subprocess.run(cmd, cwd=HERE, capture_output=True, text=True, **kw)
    if r.returncode:
        sys.exit(f"final_rows.py: {' '.join(cmd)} failed ({r.returncode}):\n{r.stderr[-2000:]}")
    return r.stdout.strip()


def alive(pid):
    """Whether the run that was started stands: the process of that id, and
    a run of this script's, since a restart gives ids out again."""
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            return b"final_rows.py\0--run\0" in f.read()
    except OSError:
        return False


def processor():
    """The processor as a row names it (`env.rs`): Linux on ARM says no model."""
    with open("/proc/cpuinfo") as f:
        named = re.search(r"^model name\s*: (.*)$", f.read(), re.M)
    return named[1] if named else "unknown"


def busy():
    """What else takes a processor, over two seconds."""
    def ticks():
        by = {}
        for p in filter(str.isdigit, os.listdir("/proc")):
            try:
                with open(f"/proc/{p}/stat") as f:
                    name, rest = f.read().split("(", 1)[1].rsplit(")", 1)
                rest = rest.split()
                by[p, name] = int(rest[11]) + int(rest[12])
            except OSError:
                continue
        return by
    a = ticks()
    time.sleep(2)
    share = 2 * os.sysconf("SC_CLK_TCK")
    return [
        f"{n} ({p}) takes {100 * (t - a[p, n]) // share}% of a processor"
        for (p, n), t in ticks().items()
        if (p, n) in a and p != str(os.getpid()) and (t - a[p, n]) * 5 > share
    ]


def found_row(out):
    """The row a run wrote, and whether passes of it were killed."""
    rows = []
    for at, dirs, files in os.walk(out):
        dirs[:] = [d for d in dirs if d != "inflight"]
        rows += [os.path.join(at, f) for f in files if f.endswith(".json")]
    if len(rows) != 1:
        return None, False
    return rows[0], "/killed/" in rows[0]


def ledger_of(out):
    """What a cut run is taken up from: its ledger, or the row of a long
    sitting, which is written as each run of it ends."""
    long_ = found_row(os.path.join(out, "long"))[0]
    if long_:
        return long_
    # A run under a pass limit has its ledger a directory further down.
    whole = [at for at, _, files in os.walk(out)
             if os.path.basename(os.path.dirname(at)) == "inflight" and "head.json" in files]
    return max(whole, key=os.path.basename) if whole else None


def state(name):
    return os.path.join(out_of(["sh", "scripts/target.sh"]), "final", name)


def finish(name, row, arms, rungs, passes, bench, dir_, code):
    """The verdict of a run that ended, and the row put in its place."""
    path, killed = found_row(os.path.join(dir_, "runs"))
    if path is None:
        print(f"{name}: RED: the run ended with {code} and left no row; its log is {dir_}/log")
        return RED
    if killed:
        print(f"{name}: RED: passes were killed under the limit (exit {code}); hand back {path}")
        return RED
    with open(path) as f:
        row_ = json.load(f)
    no = wrong(row, arms, rungs, passes, row_)
    if isinstance(row, Long):
        said, stands, words = "", True, "no gate judges a long row"
        code = 0 if code == 137 else code
    else:
        # The first version's is held to be whole and against no series.
        series = os.path.join(dir_, "no-series") if row.first else "runs"
        asked = ["--pass-limit", str(row.pass_limit())] if row.pass_limit() else []
        gate = subprocess.run(
            [bench, "gate", path, "--runs", series, "--cut", *asked],
            cwd=HERE, capture_output=True, text=True,
        )
        said = gate.stdout
        stands, words = verdict(gate.returncode)
    if code or no or not stands:
        print(said[-3000:])
        more = [f"and {len(no) - 12} more"] if len(no) > 12 else []
        print(f"{name}: RED: exit {code}; {'; '.join(no[:12] + more + [words])}; hand back {path}")
        return RED
    # The first version's is no row of the series, as its limit says.
    under = os.path.relpath(path, os.path.join(dir_, "runs"))
    if row.first:
        under = os.path.join("first-version", row.scale, os.path.basename(path))
    to = os.path.join(HERE, "runs", under)
    os.makedirs(os.path.dirname(to), exist_ok=True)
    shutil.copyfile(path, to)
    if said:
        print("\n".join(told(said)))
    print(f"{name}: stands: {words}\nrow: bench/runs/{under}\ncommit it and name it in your report")
    others = [n for n in together(name) if n != name]
    if others:
        print(f"on {row_['machine']['cpu_model']!r}, as these must be: {', '.join(others)}")
    return 0


def take(name, cpu):
    """Start the row, take it up, or say how it stands."""
    row, dir_ = rows()[name], state(name)
    said = os.path.join(dir_, "exit")
    pid = os.path.join(dir_, "pid")
    log = os.path.join(dir_, "log")
    bench = os.path.join(out_of(["sh", "scripts/target.sh"]), "release", "bench")
    out = os.path.join(dir_, "runs")
    if os.path.exists(pid) and not os.path.exists(said):
        with open(pid) as f:
            if alive(f.read().strip()):
                with open(log) as f:
                    lines = [l for l in f if "  rep " in l or "banked" in l or "bench long: " in l]
                print(f"{name}: runs. {lines[-1].strip()[:120] if lines else 'No round has ended.'}")
                return RUNS
    if os.path.exists(said):
        with open(os.path.join(dir_, "asked")) as f:
            asked = json.load(f)
        with open(said) as f:
            return finish(name, row, asked["arms"], asked["rungs"], asked["passes"], bench, dir_, int(f.read()))
    if processor() != cpu:
        # Before a build of minutes; `refusals` holds the binary's word too.
        print(f"{name}: refused: this machine's processor is {processor()!r}, and the row is of {cpu!r}")
        return REFUSED
    # Nothing is built over a run that was cut: its binary is its ledger's.
    ledger = ledger_of(out)
    if not ledger:
        for step in (["sh", "../scripts/deps.sh"], ["cargo", "build", "--release", "--bin", "bench"]):
            print("+", " ".join(step), flush=True)
            if subprocess.run(step, cwd=HERE).returncode:
                print(f"{name}: refused: {' '.join(step)} failed")
                return REFUSED
    machine = json.loads(out_of([bench, "machine"]).split("\nclass:")[0])
    pinned = re.search(r'channel = "([^"]+)"', open(f"{HERE}/../rust-toolchain.toml").read())[1]
    no = refusals(
        machine["cpu_model"],
        cpu,
        out_of([bench, "stamp"]),
        out_of(["git", "rev-parse", "HEAD"]),
        out_of(["git", "status", "--porcelain", "--untracked-files=no"]),
        pinned,
        busy(),
        "rocksdb_keeps:" in open(f"{HERE}/src/run.rs").read(),
        unflushed_here(os.path.dirname(bench)),
    )
    if no:
        print(f"{name}: refused: " + "\n  ".join(no))
        return REFUSED
    roster, rungs, passes = [], [], []
    if isinstance(row, Row):
        scale = ["--scale", row.scale] + (["--bound", str(row.limit)] if row.limit else [])
        plan = out_of([bench, "run", *scale, *row.options([]), "--print-plan"])
        rungs = [int(n) for n in re.search(r"^rungs (\S+)", plan, re.M)[1].split(",")]
        roster = re.search(r"^arms (\S+)", plan, re.M)[1].split(",")
        passes = re.search(r"^passes (\S+)", plan, re.M)[1].split(",")
        unknown = [p for p in passes if p not in WRITES]
        if unknown:
            print(f"{name}: refused: this script does not say what a pass writes: {', '.join(unknown)}")
            return REFUSED
    arms = arms_of(row, roster)
    os.makedirs(dir_, exist_ok=True)
    if not ledger and os.path.isdir(out):
        # A run cut before its first record left nothing to take up.
        shutil.rmtree(out)
    with open(os.path.join(dir_, "asked"), "w") as f:
        json.dump({"arms": arms or roster, "rungs": rungs, "passes": passes}, f)
    if "--quarter" in row.extra:
        # `ooc.sh` makes the room for the other rows under a limit.
        out_of(["sh", "scripts/room.sh", bench])
    cmd = command(row, arms, bench, out, ledger)
    with open(log, "a") as f:
        f.write("+ " + " ".join(cmd) + "\n")
    # Its stores in a directory of its own, emptied first: what a run that a
    # restart cut left of them is gigabytes, and `bench long` sweeps none.
    stores = os.path.join(dir_, "stores")
    shutil.rmtree(stores, ignore_errors=True)
    os.makedirs(stores)
    # Its own session, so that neither the end of this call nor of the shell
    # it was made from ends it; it writes the run's exit last.
    child = subprocess.Popen(
        [sys.executable, "-I", os.path.realpath(__file__), "--run", said, log, *cmd],
        cwd=HERE, start_new_session=True, env={**os.environ, "TMPDIR": stores},
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    with open(pid, "w") as f:
        f.write(str(child.pid))
    print(f"{name}: {'taken up from ' + ledger if ledger else 'started'}: {' '.join(cmd)}")
    return RUNS


def run(said, log, cmd):
    with open(log, "ab") as f:
        code = subprocess.run(cmd, stdout=f, stderr=f, stdin=subprocess.DEVNULL).returncode
    # A run a signal ended is cut, not ended: the next call takes it up.
    if code < 0 or code in (128 + signal.SIGTERM, 128 + signal.SIGINT):
        return 1
    with open(said + ".tmp", "w") as f:
        f.write(str(code))
    os.replace(said + ".tmp", said)
    return code


def stand_in(a):
    """What the suite's binary answers to the calls made here, as strict as it
    is: the first run of each row is cut after its first record."""
    get = lambda flag, or_=None: a[a.index(flag) + 1] if flag in a else or_
    if a == ["machine"]:
        print(json.dumps({"cpu_model": processor()}) + "\nclass: none")
    elif a == ["stamp"]:
        print("abc1 rustc 1.2.3 (x)")
    elif a[0] == "gate":
        with open(a[1]) as f:
            row = json.load(f)
        first = any(m["arm"] == "supdb-v0" for m in row["measurements"])
        assert "--cut" in a and (get("--runs") != "runs") == first, a
        limit = row.get("pass_limit_secs")
        print("the gate's reason")
        return 1 if limit and str(limit) != get("--pass-limit") else 3
    elif a[0] == "long":
        path = get("--row") or os.path.join(get("--out"), "long", "r.json")
        arms = {"supdb", "lmdb", "rocksdb", "supdb-heldpartinplace"}
        runs = [{"workload": get("--workloads"), "arm": x, "run": i} for x in arms for i in range(3)]
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            json.dump({"machine": {"cpu_model": "A", "mem_limit_bytes": 1 if "--quarter" in a else None},
                       "left_out": [["faster", get("--workloads"), "why"]],
                       "runs": runs if "--row" in a else runs[:1]}, f)
        if "--row" not in a:
            os.kill(os.getpid(), signal.SIGKILL)
    elif "--resume" in a:
        at = get("--resume")
        with open(f"{at}/head.json") as f:
            asked = json.load(f)
        guarantee = lambda x: "durable" if x in ("supdb", "lmdb", "supdb-v0") else "buffered"
        ms = [{"arm": x, "guarantee": guarantee(x), "size": z, "workload": w, "quantity": "q", "samples": [1.0]}
              for x in asked["arms"] for z in asked["sizes"] for w in asked["workloads"]]
        shutil.rmtree(at)
        to = os.path.join(os.path.dirname(os.path.dirname(at)), asked["scale"])
        os.makedirs(to)
        with open(f"{to}/r.json", "w") as f:
            json.dump({"machine": {"cpu_model": "A", "mem_limit_bytes": asked["bound"]},
                       "rocksdb_keeps": True, "asked": {"reps": 1},
                       "pass_limit_secs": asked["limit"], "measurements": ms, **asked["shape"]}, f)
    else:
        bound = get("--bound")
        roster = ["supdb", "lmdb", "supdb-nosync"]
        # FASTER's binding takes values of 100 bytes alone.
        roster += ["faster"] if get("--value-size", "100") == "100" else []
        top = int(get("--top"))
        sizes = [int(get("--bottom", top // 10)), top]
        if "--print-plan" in a:
            print("arms " + ",".join(roster) + "\nrungs " + ",".join(str(z) for z in sizes))
            print("passes load" + ",heldout" * ("--release" in a))
            return 0
        arms = get("--arms", ",".join(roster)).split(",")
        if set(arms) - {*roster, "supdb-v0", "supdb-v0held"}:
            return 2
        limit = get("--pass-limit")
        at = os.path.join(get("--out"), *(["limited"] if limit else []), "inflight", "20-a")
        os.makedirs(at)
        # As a row is written: what is the suite's own is not said.
        shape = {"keys": "Ids"} if get("--keys") == "ids" else {}
        if "--value-size" in a:
            shape["value_size"] = int(get("--value-size"))
        with open(f"{at}/head.json", "w") as f:
            json.dump({"arms": arms, "sizes": sizes, "scale": get("--scale"), "shape": shape,
                       "workloads": WRITES["load"] + WRITES["heldout"] * ("--release" in a),
                       "bound": bound and int(bound), "limit": limit and float(limit)}, f)
        os.kill(os.getpid(), signal.SIGKILL)
    return 0


def self_test_whole(name):
    """A row from its first call to its verdict, cut once, in a tree that
    stands in for the repository."""
    global HERE, busy, unflushed_here
    was = HERE, busy, unflushed_here, os.environ["PATH"]
    with tempfile.TemporaryDirectory() as t:
        me = f"{sys.executable} -I {os.path.realpath(__file__)} --stand-in"
        for path, text in {
            "bench/scripts/target.sh": f"echo {t}/built",
            "bench/scripts/room.sh": f"echo $1 > {t}/room",
            "bench/scripts/ooc.sh": f'b=$1; shift; exec {me} run --scale ooc --bound "$b" "$@"',
            "scripts/deps.sh": "",
            "rust-toolchain.toml": 'channel = "1.2.3"',
            "bin/git": '[ "$1" = status ] || echo abc1',
            "bin/cargo": "",
            "bench/src/run.rs": "rocksdb_keeps: true",
            "built/release/bench": f'exec {me} "$@"',
        }.items():
            os.makedirs(os.path.dirname(f"{t}/{path}"), exist_ok=True)
            with open(f"{t}/{path}", "w") as f:
                f.write(text if path.endswith(".toml") else "#!/bin/sh\n" + text + "\n")
            os.chmod(f"{t}/{path}", 0o755)
        said = io.StringIO()
        try:
            HERE, busy, unflushed_here = f"{t}/bench", lambda: [], lambda _: None
            os.environ["PATH"] = f"{t}/bin:" + was[3]
            with contextlib.redirect_stdout(said):
                codes = []
                if isinstance(rows()[name], Row):
                    # A pass it has no words for starts no run.
                    load = WRITES.pop("load")
                    refused = take(name, processor()), os.path.exists(f"{t}/built/final/{name}/pid")
                    WRITES["load"] = load
                    assert refused == (REFUSED, False), refused
                for _ in range(3):
                    codes.append(take(name, processor()))
                    with open(f"{t}/built/final/{name}/pid") as f:
                        pid = int(f.read())
                    if codes[-1] == RUNS:
                        os.waitpid(pid, 0)
        finally:
            HERE, busy, unflushed_here, os.environ["PATH"] = was
        said = said.getvalue()
        assert ("what a pass writes: load\n" in said) == isinstance(rows()[name], Row), said
        assert codes == [RUNS, RUNS, 0] and "taken up from" in said, (name, codes, said)
        long_ = isinstance(rows()[name], Long)
        assert ("the gate's reason" in said) != long_, (name, said)
        assert os.path.exists(f"{t}/room") == (long_ and "--quarter" in rows()[name].extra), name
        banked = re.search(r"^row: (.*)$", said, re.M)[1]
        assert os.path.exists(f"{t}/{banked}"), (name, banked)
        return banked


def self_test():
    all_ = rows()
    roster = ["supdb", "supdb-nocache", "lmdb", "rocksdb-tuned", "rocksdb-tuned-memtable", "rocksdb-plain",
              "supdb-nosync", "supdb-ingest", "lmdb-nosync-writemap", "rocksdb-tuned-nosync",
              "rocksdb-tuned-nosync-memtable", "supdb-heldpartinplace", "faster"]
    # The two halves of a store's are its roster, no arm in both.
    of = {n.removesuffix("-ids").rsplit("-", 1)[0] for n, r in all_.items() if r.arms != "all"}
    assert len(of) == 6, of
    for n in of:
        d, o = (arms_of(all_[f"{n}-{h}"], roster) for h in ("durable", "others"))
        assert d == roster[:6] and o == roster[6:], (n, d, o)
    assert arms_of(all_["held-out"], roster) == []
    assert arms_of(all_["first-version"], roster)[-2:] == ["supdb-v0", "supdb-v0held"]
    # A row and its twin are of one model, and so is all the bounded figure's.
    pair = ["memory-3m-others", "memory-3m-others-ids"]
    assert together(pair[0]) == together(pair[1]) == pair
    limited = together("limit-1gib-10m-others")
    assert len(limited) == 16 and "limit-1.25gib-3m-durable-ids" in limited
    assert together("long-moves") == ["long-moves"]
    # A long sitting is taken up from its own row, and is whole with every
    # run of every arm, or its word on why an arm has none.
    w = all_["long-mix100s-E-quarter"]
    assert command(w, [], "bench", "out", None) == ["bench", "long", "--workloads", "mix100s-E", "--quarter", "--out", "out"]
    assert command(all_["long-moves"], [], "bench", "out", "r")[-3:] == ["--quarter", "--row", "r"]
    long_ = lambda n, limit=1, of="mix100s-E": {
        "machine": {"mem_limit_bytes": limit}, "left_out": [["faster", of, "no scan"]],
        "runs": [{"workload": of, "arm": a, "run": i} for a in "abcd" for i in range(3)][:n]}
    assert wrong(w, [], [], [], long_(12)) == []
    for bad in (long_(11), long_(9), long_(12, None), long_(12, 1, "moves")):
        assert len(wrong(w, [], [], [], bad)) == 1, bad
    # A row and its twin differ in the keys alone.
    twins = [n for n in all_ if n.endswith("-ids")]
    assert len(twins) == 12
    for n in twins:
        a, b = (command(all_[k], [], "bench", "out", None) for k in (n[:-4], n))
        assert [x for x in b if x not in ("--keys", "ids")] == a, (a, b)
    c = command(all_["limit-1gib-10m-durable"], [], "bench", "out", None)
    assert c == ["sh", "scripts/ooc.sh", "1073741824", "--top", "10000000", "--bottom", "10000000", "--out", "out"], c
    c = command(all_["memory-3m-durable"], d, "bench", "out", None)
    assert c[:4] == ["bench", "run", "--scale", "full"] and c[c.index("--arms") + 1] == ",".join(d), c
    assert command(all_["limit-1gib-3m-others"], [], "bench", "out", "at") == ["sh", "scripts/ooc.sh", "1073741824", "--resume", "at"]
    # Each thing a row is refused for, alone.
    ok = dict(model="A", asked="A", stamp="abc1 rustc 1.2.3 (x); f", head="abc1", dirty="", pinned="1.2.3", busy=[], says=True, bare=None)
    assert refusals(**ok) == []
    for k, v in [("model", "B"), ("stamp", "abd1 rustc 1.2.3 (x)"), ("stamp", "abc1-dirty rustc 1.2.3 (x)"),
                 ("stamp", "abc1 rustc 1.2.4 (x)"), ("dirty", " M a"), ("busy", ["cc"]), ("says", False), ("bare", "/")]:
        assert len(refusals(**{**ok, k: v})) == 1, (k, v)
    # A finished row is held to what was asked of it.
    def made(**kw):
        m = lambda arm, g, size: {"arm": arm, "guarantee": g, "size": size, "workload": "load-put", "quantity": "q", "samples": [1.0] * 3}
        ms = [m("supdb", "durable", 10000000), m("lmdb", "durable", 10000000), {"arm": "floor", "guarantee": "memory", "workload": "floor"}]
        r = {"machine": {"mem_limit_bytes": GIB}, "measurements": ms, "rocksdb_keeps": True, "asked": {"reps": 3}}
        if "guarantee" in kw:
            ms[1]["guarantee"] = kw["guarantee"]
        if "size" in kw:
            ms[1]["size"] = kw["size"]
        if "limit" in kw:
            r["machine"]["mem_limit_bytes"] = kw["limit"]
        if "workload" in kw:
            ms.append({**ms[0], "workload": kw["workload"]})
        r.update({k: kw[k] for k in ("keys", "value_size") if k in kw})
        return r
    r = all_["limit-1gib-10m-durable"]
    of = [10000000], ["load-put"]
    assert wrong(r, ["supdb", "lmdb"], *of, made()) == []
    assert len(wrong(r, ["supdb", "lmdb", "faster"], *of, made())) == 1
    for kw in ({"guarantee": "buffered"}, {"size": 10}, {"limit": None}, {"keys": "Ids"},
               {"value_size": 1024}, {"workload": "heldout"}):
        assert len(wrong(r, ["supdb"], *of, made(**kw))) == 1, kw
    assert len(wrong(r, ["supdb"], *of, {**made(), "pass_limit_secs": 5.0})) == 1
    for no in ("rocksdb_keeps", "asked"):
        assert len(wrong(r, ["supdb"], *of, {**made(), no: None})) == 1, no
    # Every arm has every rep of every pass asked for in some cell, or the row
    # says why.
    both, at = ["supdb", "lmdb"], 10000000
    def one(change, **says):
        """What is said of a row with LMDB's one cell changed."""
        row_ = {**made(), **says}
        change(row_["measurements"])
        return wrong(r, both, *of, row_)
    def reps(n):
        return lambda ms: ms[1].update(samples=[1.0] * n)
    assert one(reps(2)) == ["it has 2 of 3 reps of load-put of lmdb at 10000000"]
    assert one(lambda ms: ms[1].update(workload="read")) == ["it has 0 of 3 reps of load-put of lmdb at 10000000"]
    # A cell of fewer samples beside it is no rep it did not run.
    for n in (1, 2):
        assert one(lambda ms: ms.insert(n, {**ms[1], "samples": [1.0]})) == []
    kill = {"arm": "lmdb", "size": at}
    assert one(reps(2), killed=[kill]) == [] and len(one(reps(2), killed=[{**kill, "retaken": True}])) == 1
    # The first version's arms are held to what they hold at any rung.
    cell = {"arm": "supdb-v0", "size": 1, "workload": "read", "quantity": "ops_1t", "samples": [1.0] * 3}
    v0 = lambda *ms: short_of({"asked": {"reps": 3}, "measurements": ms}, ["supdb-v0"], [1, 2], ["load"], None)
    assert v0() == [] and v0(cell, {**cell, "size": 2}) == []
    for w in ("snapshot-hold", "bound-start"):
        assert v0({**cell, "workload": w, "samples": [1.0]}) == [], w
    assert v0(cell) == ["it has 0 of 3 reps of read of supdb-v0 at 2"]
    assert v0(cell, {**cell, "size": 2, "samples": [1.0]}) == ["it has 1 of 3 reps of read of supdb-v0 at 2"]
    # What each arm writes of a plan, as a run of every arm wrote it.
    every = list(WRITES)
    lacks = lambda a, limit=None: set(written("supdb-heldpartinplace", every, None)) - written(a, every, limit)
    held = set(WRITES["threads-held"])
    no_scan = {"scan", "scan on threads", "scan-mixed", "mix100-E", "mix100s-E", "ycsb1-E"}
    assert lacks("supdb") == lacks("lmdb") == held
    assert lacks("rocksdb-plain") == held | no_scan
    assert lacks("faster") == no_scan | {w for p in ("recover", "multi", "heldout") for w in WRITES[p]}
    assert lacks("supdb", GIB) == held | {"read-cold"}
    # A pass on threads is told from the pass on one, and a memory pass that
    # was killed and a cold read refused are said by the row.
    m = lambda w, q: {"arm": "supdb", "size": 1, "workload": w, "quantity": q, "samples": [1.0]}
    f = {"asked": {"reps": 1}, "measurements": [m("read", "ops_1t"), m("read-latency", "p99_us")]}
    of_ = lambda passes, **says: short_of({**f, **says}, ["supdb"], [1], passes, None)
    assert of_(["read"]) == [] and of_(["read", "read-threaded"]) == ["it has 0 of 1 reps of read on threads of supdb at 1"]
    f["measurements"].append(m("read", "ops_2t"))
    assert of_(["read", "read-threaded"]) == []
    for p, key in (("memory", "memory_killed"), ("read-cold", "cold_refused")):
        assert len(of_([p])) == 1 and of_([p], **{key: [{"arm": "supdb", "size": 1}]}) == [], p
    # Each arm at each rung, and what a row's name says of its shape.
    assert len(wrong(r, ["lmdb"], [10, *of[0]], [], made())) == 2
    for extra, kw in ((["--keys", "ids"], {"keys": "Ids"}), (["--release"], {"workload": "heldout"}),
                      (["--value-size", "1024"], {"value_size": 1024})):
        x = Row(*of[0], *of[0], GIB, extra=extra)
        assert wrong(x, ["lmdb"], *of, made(**kw)) == [], kw
        assert len(wrong(x, ["lmdb"], *of, made())) == 1, kw
    why = ["left out: 10 rows", "not judged: 0", "no verdict: 1"]
    assert told("\n".join(["gate: x", *why, "host: y", "a", "b", "c"])) == why + ["a", "b", "c"]
    assert told("a\n") == ["a"]
    # A row is judged by nobody until ten of its scale, limit and keys, each
    # held to the minimum, stand on one machine.
    with tempfile.TemporaryDirectory() as t:
        n = 0
        def bank(times, scale="quick", held="secs", cpu="A", limit=None, keys=None, says=None, mount="ext4 rw"):
            nonlocal n
            os.makedirs(os.path.join(t, scale), exist_ok=True)
            for _ in range(times):
                n += 1
                with open(os.path.join(t, scale, f"{n}.json"), "w") as f:
                    json.dump({"machine": {"cpu_model": cpu, "cpus": 4, "mem_limit_bytes": limit, "filesystem": mount},
                               **({} if says is None else {"min_pass_secs": says}), "keys": keys, "measurements": [{"quantity": held}]}, f)
        w = all_["held-out"]
        nobody = lambda r: "nobody judges its cells" in judged_by(r, t)
        assert nobody(w) and of_its_class(w, t) == 0
        for other in ({"held": "ops"}, {"scale": "full"}, {"limit": GIB}, {"keys": "Ids"}, {"says": 0.2}, {"says": 0.0},
                      {"mount": "ext4 rw,nobarrier"}, {"mount": "ext4 rw,barrier=0"}, {"mount": "apfs"}, {"mount": None}):
            bank(WINDOW, **other)
            assert of_its_class(w, t) == 0, other
        x = all_["memory-to-1m-durable"]
        assert of_its_class(x, t) == WINDOW and not nobody(x)
        bank(WINDOW - 1)
        bank(WINDOW - 1, cpu="B")
        assert of_its_class(w, t) == WINDOW - 1 and nobody(w)
        bank(1, held="secs_3t", says=MINIMUM)
        assert of_its_class(w, t) == WINDOW and not nobody(w) and nobody(all_["first-version"])
    with open(os.path.join(HERE, "src", "gate.rs")) as f:
        assert f"pub const WINDOW: usize = {WINDOW};" in f.read()
    with open(os.path.join(HERE, "src", "run.rs")) as f:
        assert f"pub const MIN_PASS_SECS: f64 = {MINIMUM};" in f.read()
    assert [verdict(c)[0] for c in (0, 3, 1, 4, 2, 137)] == [True, True] + [False] * 4
    # A run's exit is written once it ended, and not where a signal cut it.
    with tempfile.TemporaryDirectory() as t:
        said, log = f"{t}/exit", f"{t}/log"
        run(said, log, ["sh", "-c", "kill -9 $$"])
        assert not os.path.exists(said)
        run(said, log, ["sh", "-c", "echo hello; exit 3"])
        assert open(said).read() == "3" and "hello" in open(log).read()
        os.makedirs(f"{t}/long")
        open(f"{t}/long/r.json", "w").write("{}")
        assert ledger_of(t) == f"{t}/long/r.json"
        shutil.rmtree(f"{t}/long")
        # The row is the one file out of the ledger, and a ledger the one with its head.
        assert found_row(t) == (None, False) and ledger_of(t) is None
        os.makedirs(f"{t}/inflight/20-a")
        assert ledger_of(t) is None
        for p in ("inflight/20-a/head.json", "killed/ooc/x.json"):
            os.makedirs(os.path.dirname(f"{t}/{p}"), exist_ok=True)
            open(f"{t}/{p}", "w").write("{}")
        assert ledger_of(t) == f"{t}/inflight/20-a"
        assert found_row(t) == (f"{t}/killed/ooc/x.json", True)
    assert not alive(os.getppid()) and not alive(1 << 30)
    # No row is of a disk that no sync flushes: none starts there, and one that
    # was taken there does not stand.
    mounts = "\n".join((
        "/dev/a / ext4 rw,nobarrier 0 0", "/dev/b /home ext4 rw 0 0", "/dev/c /home/x ext4 rw,barrier=0 0 0",
        "/dev/d /mnt/a ext4 rw,nobarrier 0 0", "/dev/e /mnt ext4 rw 0 0"))
    for path, on in (("/", "/"), ("/homes", "/"), ("/home", None), ("/home/x/y", "/home/x"), ("/home/xy", None), ("/mnt/a", None)):
        assert unflushed(path, mounts) == on, path
    (said,) = refusals(**{**ok, "bare": "/"})
    assert said.endswith("mount -o remount,barrier=1 /"), said
    for mount, stands in (("ext4 rw,nobarrier,discard", False), ("ext4 rw,barrier=0", False), ("ext4 rw,discard", True)):
        row_ = made()
        row_["machine"]["filesystem"] = mount
        assert (wrong(r, both, *of, row_) == []) == stands, mount
    # Every row, cut once, taken up and told to stand. A run is looked for in
    # Linux's /proc, and a row is taken there alone.
    if sys.platform != "linux":
        print("final_rows.py self-test: ok, but for a row from its start to its verdict, which is Linux's")
        return 0
    banked = {n: self_test_whole(n) for n in all_}
    assert banked["first-version"] == "bench/runs/first-version/quick/r.json", banked
    assert banked["limit-1gib-3m-others"] == "bench/runs/ooc/r.json" and banked["held-out"] == "bench/runs/quick/r.json"
    print("final_rows.py self-test: ok")
    return 0


def main(a):
    if a[:1] == ["--self-test"]:
        return self_test()
    if a[:1] == ["--stand-in"]:
        return stand_in(a[1:])
    if a[:1] == ["--run"]:
        return run(a[1], a[2], a[3:])
    if a == ["--machine"]:
        print(processor())
        return 0
    if a == ["--list"]:
        for n, r in rows().items():
            print(f"{n:<26} {' '.join(command(r, [], 'bench', 'OUT', None))}"
                  + ("" if r.arms == "all" else f" ({r.arms} arms)"))
        print("\nWhat judges each once it is taken:")
        for n, r in rows().items():
            print(f"  {n:<26} {judged_by(r, os.path.join(HERE, 'runs'))}")
        print("Whether the engine got slower is `perf`'s to say, in main.yml at the commit the rows are of.")
        sets = {tuple(together(n)) for n in rows()}
        print("\nOn one model of processor, each line:")
        for of in sorted(s for s in sets if len(s) > 1):
            print("  " + " ".join(of))
        return 0
    if len(a) == 3 and a[0] in rows() and a[1] == "--cpu":
        return take(a[0], a[2])
    print(__doc__, file=sys.stderr)
    return REFUSED


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
