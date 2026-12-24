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
with something else. A disk too small for a rung ends the run, whose log says
what it needs.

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
    """Every row by name. The rung that takes hours in memory is two rows,
    by what a commit survives: a cell is between two arms of one guarantee."""
    K, M = 1000, 1000 * 1000
    pairs = {
        "memory-to-1m": Row(None, M),
        "memory-3m-durable": Row(3 * M, 3 * M, arms="durable"),
        "memory-3m-others": Row(3 * M, 3 * M, arms="others"),
        "limit-1gib-3m": Row(3 * M, 3 * M, GIB),
        "limit-1gib-10m": Row(10 * M, 10 * M, GIB),
        "limit-1.25gib-3m": Row(3 * M, 3 * M, GIB * 5 // 4),
        "limit-1.25gib-10m": Row(10 * M, 10 * M, GIB * 5 // 4),
    }
    all_ = dict(pairs)
    all_.update({n + "-ids": r.ids() for n, r in pairs.items()})
    kib = ["--value-size", "1024"]
    all_["limit-1gib-30m"] = Row(30 * M, 30 * M, GIB)
    all_["values-1kib-to-1m"] = Row(None, M, extra=kib)
    all_["values-1kib-3m-durable"] = Row(3 * M, 3 * M, arms="durable", extra=kib)
    all_["values-1kib-3m-others"] = Row(3 * M, 3 * M, arms="others", extra=kib)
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


def refusals(model, asked, stamp, head, dirty, pinned, busy, says):
    """Why a row is not started here; empty where it may be."""
    no = []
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


def wrong(row, arms, rungs, found):
    """What a finished row does not hold of what was asked of it."""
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
    asked = (found.get("asked") or {}).get("reps")
    if not asked:
        no.append("it does not say how many reps were asked for")
    else:
        # The most samples of any cell of the arm there: some take a rep in
        # fewer. An arm killed there is the gate's to fail.
        reps = {}
        for m in ms:
            if m.get("size") and m["arm"] != "floor":
                at = m["arm"], m["size"]
                reps[at] = max(reps.get(at, 0), len(m["samples"]))
        dead = {(k["arm"], k["size"]) for k in found.get("killed", []) if not k.get("retaken")}
        less = [f"{n} of {a} at {z}" for (a, z), n in reps.items() if n < asked and (a, z) not in dead]
        if less:
            no.append(f"of {asked} reps it has " + ", ".join(less))
    if found.get("pass_limit_secs") != row.pass_limit():
        no.append(f"its pass limit is {found.get('pass_limit_secs')}")
    return no


def verdict(gate):
    """What `bench gate`'s exit says: whether the row stands, and in words."""
    return {
        0: (True, "bench gate passed it"),
        3: (True, "bench gate gave no verdict, for the reason above"),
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
    with open("/proc/cpuinfo") as f:
        return re.search(r"^model name\s*: (.*)$", f.read(), re.M)[1]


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


def finish(name, row, arms, rungs, bench, dir_, code):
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
    no = wrong(row, arms, rungs, row_)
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
        print(f"{name}: RED: exit {code}; {'; '.join(no + [words])}; hand back {path}")
        return RED
    # The first version's is no row of the series, as its limit says.
    under = os.path.relpath(path, os.path.join(dir_, "runs"))
    if row.first:
        under = os.path.join("first-version", row.scale, os.path.basename(path))
    to = os.path.join(HERE, "runs", under)
    os.makedirs(os.path.dirname(to), exist_ok=True)
    shutil.copyfile(path, to)
    if said:
        print("\n".join(said.strip().splitlines()[-3:]))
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
            return finish(name, row, asked["arms"], asked["rungs"], bench, dir_, int(f.read()))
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
    )
    if no:
        print(f"{name}: refused: " + "\n  ".join(no))
        return REFUSED
    roster, rungs = [], []
    if isinstance(row, Row):
        scale = ["--scale", row.scale] + (["--bound", str(row.limit)] if row.limit else [])
        plan = out_of([bench, "run", *scale, *row.options([]), "--print-plan"])
        rungs = [int(n) for n in re.search(r"^rungs (\S+)", plan, re.M)[1].split(",")]
        roster = re.search(r"^arms (\S+)", plan, re.M)[1].split(",")
    arms = arms_of(row, roster)
    os.makedirs(dir_, exist_ok=True)
    if not ledger and os.path.isdir(out):
        # A run cut before its first record left nothing to take up.
        shutil.rmtree(out)
    with open(os.path.join(dir_, "asked"), "w") as f:
        json.dump({"arms": arms or roster, "rungs": rungs}, f)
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
        arms = {"supdb", "lmdb", "rocksdb", "supdb-heldpart"}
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
        ms = [{"arm": x, "guarantee": guarantee(x), "size": z, "workload": w, "samples": [1.0]}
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
                       "workloads": ["load"] + ["heldout"] * ("--release" in a),
                       "bound": bound and int(bound), "limit": limit and float(limit)}, f)
        os.kill(os.getpid(), signal.SIGKILL)
    return 0


def self_test_whole(name):
    """A row from its first call to its verdict, cut once, in a tree that
    stands in for the repository."""
    global HERE, busy
    was = HERE, busy, os.environ["PATH"]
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
            HERE, busy = f"{t}/bench", lambda: []
            os.environ["PATH"] = f"{t}/bin:" + was[2]
            with contextlib.redirect_stdout(said):
                codes = []
                for _ in range(3):
                    codes.append(take(name, processor()))
                    with open(f"{t}/built/final/{name}/pid") as f:
                        pid = int(f.read())
                    if codes[-1] == RUNS:
                        os.waitpid(pid, 0)
        finally:
            HERE, busy, os.environ["PATH"] = was
        said = said.getvalue()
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
              "rocksdb-tuned-nosync-memtable", "supdb-heldnoframes", "faster"]
    # The two halves of a rung are its roster, no arm in both.
    d, o = (arms_of(all_[f"memory-3m-{k}"], roster) for k in ("durable", "others"))
    assert d == roster[:6] and o == roster[6:], (d, o)
    assert arms_of(all_["memory-to-1m"], roster) == []
    assert arms_of(all_["first-version"], roster)[-2:] == ["supdb-v0", "supdb-v0held"]
    # A row and its twin are of one model, and so is all the bounded figure's.
    assert together("memory-to-1m") == together("memory-to-1m-ids") == ["memory-to-1m", "memory-to-1m-ids"]
    assert len(together("limit-1gib-30m")) == 9 and "limit-1.25gib-3m-ids" in together("limit-1gib-10m")
    assert together("long-moves") == ["long-moves"]
    # A long sitting is taken up from its own row, and is whole with every
    # run of every arm, or its word on why an arm has none.
    w = all_["long-mix100s-E-quarter"]
    assert command(w, [], "bench", "out", None) == ["bench", "long", "--workloads", "mix100s-E", "--quarter", "--out", "out"]
    assert command(all_["long-moves"], [], "bench", "out", "r")[-3:] == ["--quarter", "--row", "r"]
    long_ = lambda n, limit=1, of="mix100s-E": {
        "machine": {"mem_limit_bytes": limit}, "left_out": [["faster", of, "no scan"]],
        "runs": [{"workload": of, "arm": a, "run": i} for a in "abcd" for i in range(3)][:n]}
    assert wrong(w, [], [], long_(12)) == []
    for bad in (long_(11), long_(9), long_(12, None), long_(12, 1, "moves")):
        assert len(wrong(w, [], [], bad)) == 1, bad
    # A row and its twin differ in the keys alone.
    twins = [n for n in all_ if n.endswith("-ids")]
    assert len(twins) == 7
    for n in twins:
        a, b = (command(all_[k], [], "bench", "out", None) for k in (n[:-4], n))
        assert [x for x in b if x not in ("--keys", "ids")] == a, (a, b)
    c = command(all_["limit-1gib-30m"], [], "bench", "out", None)
    assert c == ["sh", "scripts/ooc.sh", "1073741824", "--top", "30000000", "--bottom", "30000000", "--out", "out"], c
    c = command(all_["memory-3m-durable"], d, "bench", "out", None)
    assert c[:4] == ["bench", "run", "--scale", "full"] and c[c.index("--arms") + 1] == ",".join(d), c
    assert command(all_["limit-1gib-3m"], [], "bench", "out", "at") == ["sh", "scripts/ooc.sh", "1073741824", "--resume", "at"]
    # Each thing a row is refused for, alone.
    ok = dict(model="A", asked="A", stamp="abc1 rustc 1.2.3 (x); f", head="abc1", dirty="", pinned="1.2.3", busy=[], says=True)
    assert refusals(**ok) == []
    for k, v in [("model", "B"), ("stamp", "abd1 rustc 1.2.3 (x)"), ("stamp", "abc1-dirty rustc 1.2.3 (x)"),
                 ("stamp", "abc1 rustc 1.2.4 (x)"), ("dirty", " M a"), ("busy", ["cc"]), ("says", False)]:
        assert len(refusals(**{**ok, k: v})) == 1, (k, v)
    # A finished row is held to what was asked of it.
    def made(**kw):
        m = lambda arm, g, size: {"arm": arm, "guarantee": g, "size": size, "workload": "load", "samples": [1.0] * 3}
        ms = [m("supdb", "durable", 30000000), m("lmdb", "durable", 30000000), {"arm": "floor", "guarantee": "memory", "workload": "floor"}]
        r = {"machine": {"mem_limit_bytes": GIB}, "measurements": ms, "rocksdb_keeps": True, "asked": {"reps": 3}}
        if "guarantee" in kw:
            ms[1]["guarantee"] = kw["guarantee"]
        if "size" in kw:
            ms[1]["size"] = kw["size"]
        if "limit" in kw:
            r["machine"]["mem_limit_bytes"] = kw["limit"]
        if "workload" in kw:
            ms[0]["workload"] = kw["workload"]
        r.update({k: kw[k] for k in ("keys", "value_size") if k in kw})
        return r
    r = all_["limit-1gib-30m"]
    of = [30000000]
    assert wrong(r, ["supdb", "lmdb"], of, made()) == []
    assert len(wrong(r, ["supdb", "lmdb", "faster"], of, made())) == 1
    for kw in ({"guarantee": "buffered"}, {"size": 10}, {"limit": None}, {"keys": "Ids"},
               {"value_size": 1024}, {"workload": "heldout"}):
        assert len(wrong(r, ["supdb"], of, made(**kw))) == 1, kw
    assert len(wrong(r, ["supdb"], of, {**made(), "pass_limit_secs": 5.0})) == 1
    for no in ("rocksdb_keeps", "asked"):
        assert len(wrong(r, ["supdb"], of, {**made(), no: None})) == 1, no
    # Every arm has every rep in some cell, or was killed there.
    short = made()
    short["measurements"][1]["samples"] = [1.0] * 2
    assert wrong(r, ["supdb"], of, short) == ["of 3 reps it has 2 of lmdb at 30000000"]
    kill = {"arm": "lmdb", "size": 30000000}
    assert wrong(r, ["supdb"], of, {**short, "killed": [kill]}) == []
    assert len(wrong(r, ["supdb"], of, {**short, "killed": [{**kill, "retaken": True}]})) == 1
    for n in (3, 1):
        short["measurements"].append({**short["measurements"][1], "samples": [1.0] * n})
    assert wrong(r, ["supdb"], of, short) == []
    # Each arm at each rung, and what a row's name says of its shape.
    assert len(wrong(r, ["supdb"], [10, *of], made())) == 2
    for extra, kw in ((["--keys", "ids"], {"keys": "Ids"}), (["--release"], {"workload": "heldout"}),
                      (["--value-size", "1024"], {"value_size": 1024})):
        x = Row(*of, *of, GIB, extra=extra)
        assert wrong(x, ["supdb"], of, made(**kw)) == [], kw
        assert len(wrong(x, ["supdb"], of, made())) == 1, kw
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
    # Every row, cut once, taken up and told to stand.
    banked = {n: self_test_whole(n) for n in all_}
    assert banked["first-version"] == "bench/runs/first-version/quick/r.json", banked
    assert banked["limit-1gib-3m"] == "bench/runs/ooc/r.json" and banked["held-out"] == "bench/runs/quick/r.json"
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
