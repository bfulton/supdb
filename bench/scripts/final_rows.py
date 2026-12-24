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


def refusals(model, asked, stamp, head, dirty, pinned, busy):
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
    if busy:
        no.append("the machine is not idle: " + "; ".join(busy))
    return no


def wrong(row, arms, found):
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
    sizes = {m["size"] for m in ms if m.get("size") and m["arm"] != "floor"}
    if max(sizes, default=0) != row.top or (row.bottom and min(sizes, default=0) != row.bottom):
        no.append(f"its stores are of {sorted(sizes)} keys")
    held = {m["arm"]: m["guarantee"] for m in ms if m["arm"] != "floor"}
    missing = [a for a in arms if a not in held]
    if missing:
        no.append("it lacks " + ", ".join(missing))
    odd = [a for a, g in held.items() if (g == "durable") != durable(a)]
    if odd:
        no.append("its guarantee is not what the name says: " + ", ".join(odd))
    if (found["machine"].get("mem_limit_bytes") or None) != row.limit:
        no.append(f"its memory limit is {found['machine'].get('mem_limit_bytes')}")
    return no


def verdict(gate):
    """What `bench gate`'s exit says: whether the row stands, and in words."""
    return {
        0: (True, "bench gate passed it"),
        3: (True, "bench gate did not judge it: fewer than ten rows of its class stand before it"),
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
    at = os.path.join(out, "inflight")
    dirs = [d for d in os.listdir(at) if os.path.isdir(os.path.join(at, d))] if os.path.isdir(at) else []
    whole = [d for d in dirs if os.path.exists(os.path.join(at, d, "head.json"))]
    return os.path.join(at, max(whole)) if whole else None


def state(name):
    return os.path.join(out_of(["sh", "scripts/target.sh"]), "final", name)


def finish(name, row, arms, bench, dir_, code):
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
    no = wrong(row, arms, row_)
    if isinstance(row, Long):
        said, stands, words = "", True, "no gate judges a long row"
        code = 0 if code == 137 else code
    else:
        # The first version's is held to be whole and against no series.
        series = os.path.join(dir_, "no-series") if row.first else "runs"
        gate = subprocess.run(
            [bench, "gate", path, "--runs", series, "--cut"], cwd=HERE, capture_output=True, text=True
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
        roster = open(os.path.join(dir_, "arms")).read().split(",")
        with open(said) as f:
            return finish(name, row, [a for a in roster if a], bench, dir_, int(f.read()))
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
    )
    if no:
        print(f"{name}: refused: " + "\n  ".join(no))
        return REFUSED
    roster = []
    if isinstance(row, Row):
        scale = ["--scale", row.scale] + (["--bound", str(row.limit)] if row.limit else [])
        plan = out_of([bench, "run", *scale, "--top", str(row.top), "--print-plan"])
        roster = re.search(r"^arms (\S+)", plan, re.M)[1].split(",")
    arms = arms_of(row, roster)
    os.makedirs(dir_, exist_ok=True)
    if not ledger and os.path.isdir(out):
        # A run cut before its first record left nothing to take up.
        shutil.rmtree(out)
    with open(os.path.join(dir_, "arms"), "w") as f:
        f.write(",".join(arms or roster))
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


def self_test():
    all_ = rows()
    roster = ["supdb", "supdb-nocache", "lmdb", "rocksdb-tuned", "rocksdb-plain", "supdb-nosync",
              "supdb-ingest", "lmdb-nosync-writemap", "rocksdb-tuned-nosync", "supdb-heldnoframes", "faster"]
    # The two halves of a rung are its roster, no arm in both.
    d, o = (arms_of(all_[f"memory-3m-{k}"], roster) for k in ("durable", "others"))
    assert d == roster[:5] and o == roster[5:], (d, o)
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
    assert wrong(w, [], long_(12)) == []
    for bad in (long_(11), long_(9), long_(12, None), long_(12, 1, "moves")):
        assert len(wrong(w, [], bad)) == 1, bad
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
    ok = dict(model="A", asked="A", stamp="abc1 rustc 1.2.3 (x); f", head="abc1", dirty="", pinned="1.2.3", busy=[])
    assert refusals(**ok) == []
    for k, v in [("model", "B"), ("stamp", "abd1 rustc 1.2.3 (x)"), ("stamp", "abc1-dirty rustc 1.2.3 (x)"),
                 ("stamp", "abc1 rustc 1.2.4 (x)"), ("dirty", " M a"), ("busy", ["cc"])]:
        assert len(refusals(**{**ok, k: v})) == 1, (k, v)
    # A finished row is held to what was asked of it.
    def made(**kw):
        m = lambda arm, g, size: {"arm": arm, "guarantee": g, "size": size}
        ms = [m("supdb", "durable", 30000000), m("lmdb", "durable", 30000000), {"arm": "floor", "guarantee": "memory"}]
        r = {"machine": {"mem_limit_bytes": GIB}, "measurements": ms}
        if "guarantee" in kw:
            ms[1]["guarantee"] = kw["guarantee"]
        if "size" in kw:
            ms[1]["size"] = kw["size"]
        if "limit" in kw:
            r["machine"]["mem_limit_bytes"] = kw["limit"]
        return r
    r = all_["limit-1gib-30m"]
    assert wrong(r, ["supdb", "lmdb"], made()) == []
    assert len(wrong(r, ["supdb", "lmdb", "faster"], made())) == 1
    for kw in ({"guarantee": "buffered"}, {"size": 10}, {"limit": None}):
        assert len(wrong(r, ["supdb"], made(**kw))) == 1, kw
    assert [verdict(c)[0] for c in (0, 3, 1, 2, 137)] == [True, True, False, False, False]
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
    print("final_rows.py self-test: ok")
    return 0


def main(a):
    if a[:1] == ["--self-test"]:
        return self_test()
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
