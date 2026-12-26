#!/usr/bin/env python3
"""duet.py: two builds of the suite run as a duet, on one CPU at one moment.

    duet.py run BASE HEAD [--seconds N] [--shard I/N] [--cpu C] [--spent FILE]
                          [--suite DIR] [--judge-cpu] [TEST...]
    duet.py collect BASE HEAD OUT --runs N [--cpu C] TEST...
    duet.py chances
    duet.py --self-test

A test is ARM:PASS:SIZE. A run is one process of each build, both held to one
CPU, meeting where each pass starts and ending it together (`src/duet.rs`):
the kernel alternates them every few milliseconds, so what a neighbour of the
host takes from one it takes from the other. A run's ratio is head's rate over
base's. BASE and HEAD are a binary each, or a directory of one build linked in
many orders (`cc-layouts.sh`), of which each run takes the next.

`run` takes the tests in one order: the ones that failed last on GitHub, the
latest first, then `duet-seed.txt`'s, then the rest, the smallest stores
first. Each is run until every rate of it is slower, or not slower by
MARGIN (a time by its own, TIMES, and printed as the rate it makes), or LOOKS
is spent. The first test is carried to its end whatever the clock says. One
after it whose next look cannot come in what is left of the clock, by a run of
it or of its arm's pass at a smaller size, is passed over and named. One that
reads slower has a second sitting of its own runs, GAP seconds or more after
the first, and fails if it reads slower there too. The clock stops the run
between two processes, and the test it cuts has no verdict; a second sitting
owed is held past the clock, until a test has failed. Exit 1 where a test is
slower, 2 where one did not run, none came to its end, or a second sitting
did not measure in more than half its runs what was slower in the first. A test that ends with
LOOKS spent and a rate not settled fails nothing: it is printed with the loss
its runs do not rule out and the one they do, and, where its runs are of two
shapes or more, with how many are of each. A cell that a side says it has no
value for (`Row::left_out`) is not measured in that run; one that one build
alone lacks run after run ends 2.

A loss that is meant is a line of `slower.txt`, and the test is judged as if
the base were that much slower. `--spent` is the base's copy of that file:
the lines it lacks are the change's own and are counted, and without it none is.

Where both builds carry the base's suite (`duet.sh`), `--suite` holds the
base's copies of this file and of `src/engines.rs`. The tests are then the
passes and the arms both suites have, each other named in a line and not run,
and a quantity is judged, left out or less-is-better by what either suite says
of its name.

The CPU an operation took is judged of a load (LOADS_CPU). Any other's is
printed, and judged only under `--judge-cpu`.

`chances` prints what a first sitting says of a count that grew, by how far its
runs part.

A shard is every Nth test from the Ith, for N machines to share them, and is
run in the same order.

`collect` writes every pair, a line of JSON a run, and judges nothing.
"""
import argparse
import collections
import concurrent.futures
import contextlib
import fnmatch
import glob
import importlib.util
import io
import json
import math
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import traceback
import types
import unittest.mock

# Short, since a run is of one order of the functions and it is over many
# orders that a rate is judged.
REPS = 1
PASS_MS = 200


class DidNotRun(Exception):
    """A side that failed: no verdict, exit 2."""


# How often a rate of one build against itself may read slower, a look.
CHANCE = 1e-5
# The runs after which a rate is judged, each with Student's t there at
# CHANCE (slower) and at one in a hundred (not slower). None reads slower
# before 18, the fewest runs whose signs alone are rarer than CHANCE.
LOOKS = {8: (10.1, 3.0), 12: (7.1, 2.72), 18: (5.83, 2.57), 27: (5.2, 2.48), 40: (4.85, 2.43)}
# A rate is slower only by this much or more, and is settled as not slower
# once a loss of MARGIN is ruled out. In logs, as every ratio here.
LEAST = 0.02
MARGIN = 0.03
# A second sitting: how long after the first, and how often one build against
# itself may read slower in it.
GAP = 60
AGAIN = 1e-3
# Runs that agree better than this by luck are not taken at their word.
SPREAD = 0.004

# The passes a duet can time, in the order they are run.
PASSES = (
    "scan lag scan-threaded scan-mixed read read-absent mixes beside mixes-scrambled load load-put recover multi"
).split()
# The suite's others (`Passes::NAMES`, src/run.rs), each with why not.
# `threads-held` is no name of a pass: it is the threaded mixes a row runs for
# FASTER's guarantee alone, whose arms no build of a duet has.
UNTIMED = {
    "read-cold": "it holds the machine to be steady",
    "read-threaded": "its threads contend across cores, and a duet has one",
    "mixes-threaded": "its threads contend across cores, and a duet has one",
    "memory": "it reads bytes held, and no rate",
    "beside-paced": "its writer keeps to a clock, whatever its engine could take",
    "ycsb": "its workloads that write sync at each one, which is the device's rate",
}
RATE = re.compile(r"(entries|reads|ops|updates)_per_s")
# The CPU an operation takes over every thread of its process, fewer the
# better, printed beside the rates and judged as one: a load's always, any
# other's under `--judge-cpu` alone. The two sides share a CPU, so a thread
# one of them runs beside its pass takes as much from the other as from its
# own, and their rates' ratio stands: this is the quantity that thread is in.
CPU = re.compile(r" cpu_us_per_op")
LOADS_CPU = re.compile(r"^load(-shuffled|-put)? cpu_us_per_op$")
# A burst of a few hundred updates, over before the two sides have shared it;
# and readers beside writers on one CPU, whose rate is the kernel's division of
# it between them.
# So is the CPU of a burst, and of readers and writers an operation of both.
UNPAIRED = re.compile(
    r"^scan-lag updates_per_s|^beside-rewrite reads_per_s(_1t)?$|^(lag-burst|beside-rewrite|multi) cpu_"
)
# Read off the store and the calls it made. One build's runs agree on each to
# within the hundredth that `verdict` lets pass, but for one that follows time:
# `replayed_log_bytes`. The writer is killed once its last batch is
# acknowledged, and where a seal is then landing, the log it covers is replayed
# in one run and not in the next, so the count is of two shapes. A build that
# loads faster, or whose seals land later, moves how often it is of each. In
# a row nothing judges it, nor the live table's bytes (`gate::is_record`).
COUNTS = re.compile(
    r"^load (handed_bytes_per_byte|bytes_on_disk_per_byte)$"
    r"|^recover\S* (\S*read_bytes|replayed_log_bytes|replayed_table_bytes)$"
    r"|^snapshot-hold kept_disk_bytes_per_byte$"
)
# Times, less being better, each with the loss that is ruled out before it is
# settled as none: an open lasts a few milliseconds and a load's tail is a few
# of its commits, so one run of either says less than a rate's does. Not the
# tail beside a reader, nor a first read or a cold open, which are the kernel's
# division of the CPU and the device's answer.
TIMES = (
    (re.compile(r"^recover\S* open_ms$"), 0.10),
    (re.compile(r"^load\S* commit_p99_us$"), 0.25),
)


def margin(q):
    """The loss of `q` a verdict of not slower rules out."""
    return next((m for name, m in TIMES if name.search(q)), MARGIN)


def lower(q):
    """Whether less of `q` is better."""
    return bool(COUNTS.search(q) or CPU.search(q)) or margin(q) != MARGIN


@contextlib.contextmanager
def speaking(theirs):
    """This module's rules with those of `theirs`, the base's copy of it, for
    rows whose names are the base's suite's."""

    def either(name):
        return re.compile("|".join(m.pattern for m in (globals()[name], getattr(theirs, name))))

    rules = {name: either(name) for name in ("RATE", "UNPAIRED", "COUNTS")}
    # A base older than the times has none.
    rules["TIMES"] = TIMES + tuple(getattr(theirs, "TIMES", ()))
    with unittest.mock.patch.multiple(sys.modules[__name__], **rules):
        yield


def suite_at(path):
    """The base's copy of this file in `path`, as a module, with its ARMS."""
    spec = importlib.util.spec_from_file_location("duet_of_the_base", os.path.join(path, "duet.py"))
    theirs = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(theirs)
    with open(os.path.join(path, "engines.rs")) as f:
        theirs.ARMS = roster(f.read())
    return theirs


def build(path, i):
    """The binary of the build at `path` that run `i` takes."""
    path = os.path.abspath(path)
    return os.path.join(path, str(i % len(os.listdir(path)))) if os.path.isdir(path) else path


def quantity(m):
    return m["workload"] + " " + m["quantity"]


# What a row says of a cell one arm's pass has no value for (`Row::left_out`).
LEFT_OUT = re.compile(r"(\S+ \S+) at \d+, rep \d+: (.*)")


class LeftOut(list):
    """No ratio of a run: `side` alone (0 the base) said it has no value for
    the quantity, and `why`."""

    def __init__(self, side, why):
        super().__init__()
        self.side, self.why = side, why


def judged(q):
    return (lower(q) or bool(RATE.search(q))) and not UNPAIRED.search(q)


# Measurement only: what each side of the last run read for itself.
SAID = {}


def disk():
    """Megabytes dirty and under writeback."""
    with open("/proc/meminfo") as f:
        kb = {line.split(":")[0]: int(line.split()[1]) for line in f}
    return f"dirty {kb['Dirty'] / 1024:.0f} writeback {kb['Writeback'] / 1024:.0f} MB"


class Trace:
    """The disk's order of both sides' writes and flushes, and their syncs, by
    the kernel's own events in an instance of tracefs, counted a run at a
    time (`commits`, `big_writes`). `why` says why it cannot be had."""

    ROOT = "/sys/kernel/tracing"
    AT = ROOT + "/instances/supdb-duet"
    LINE = re.compile(r"^.{16,}?-(\d+)\s+\(\s*([\d-]+)\) \[\d+\]\s+\S+\s+([\d.]+): (\w+)(: |\(| -> )(.*)$")
    BLOCK = re.compile(r"^\d+,\d+ (\S+) .*?(\d+) \+ (\d+)[ ,]")

    def __init__(self):
        self.why = self.root(
            f"mountpoint -q {self.ROOT} || mount -t tracefs nodev {self.ROOT}; mkdir -p {self.AT} && cd {self.AT} && "
            "echo 0 > tracing_on && echo mono > trace_clock && echo 8192 > buffer_size_kb && echo 1 > options/record-tgid && "
            "echo 1 > events/block/block_rq_issue/enable && echo 1 > events/block/block_rq_complete/enable && "
            "for e in fdatasync fsync sync_file_range; do for s in enter exit; do "
            "echo 1 > events/syscalls/sys_${s}_$e/enable; done; done"
        )[1]
        print("host: the disk's order is " + (f"not had: {self.why}" if self.why else "traced"), flush=True)

    @staticmethod
    def root(script):
        """What `script` printed as root, and why it failed."""
        cmd = ["sh", "-c", script] if os.geteuid() == 0 else ["sudo", "-n", "sh", "-c", script]
        try:
            p = subprocess.run(cmd, capture_output=True, text=True)
        except OSError as e:
            return "", str(e)
        return p.stdout, None if p.returncode == 0 else (p.stderr.strip()[-200:] or f"exit {p.returncode}")

    def start(self):
        if not self.why:
            self.why = self.root(f"cd {self.AT} && echo > trace && echo 1 > tracing_on")[1]

    def stop(self, i, test, said):
        """Of the run just made: what its line says, and its events kept."""
        if self.why:
            return "not traced"
        text, why = self.root(
            f"cd {self.AT} && echo 0 > tracing_on && cat trace && grep -hE '^(overrun|dropped)' per_cpu/cpu*/stats"
        )
        if why:
            return f"not traced: {why}"
        lost = sum(int(n) for n in re.findall(r"^(?:overrun|dropped events): (\d+)", text, re.M))
        kept = []
        for line in text.splitlines():
            m = self.LINE.match(line)
            if not m:
                continue
            side = said["pids"].index(int(m[2])) if m[2].isdigit() and int(m[2]) in said["pids"] else 2
            if m[4].startswith("block_rq"):
                b = self.BLOCK.match(m[6])
                if b and ("W" in b[1] or "F" in b[1]):
                    kept.append((m[3], "I" if m[4].endswith("issue") else "C", side, m[1], b[1], b[2], b[3]))
            elif side < 2:
                kept.append((m[3], ("exit " if ">" in m[5] else "enter ") + m[4][4:], side, m[1]))
        lost = f"{lost} events lost, " if lost else ""
        try:
            return "traced, " + lost + (big_writes(kept) if ":recover:" in test else commits(kept, said["pids"]))
        except (ValueError, IndexError) as e:
            return f"traced and not counted: {e!r}"


def writes_and_syncs(kept):
    """[(asked, done, side, thread, kind, sector, sectors)] of the disk, and
    [(began, ended, side, thread, call)], each in the order they began."""
    asked, begun, writes, syncs = {}, {}, [], []
    for e in kept:
        at = float(e[0])
        if e[1] == "I":
            asked[e[5]] = at, e[2], e[3], e[4], int(e[5]), int(e[6])
        elif e[1] == "C":
            if e[5] in asked:
                w = asked.pop(e[5])
                writes.append((w[0], at, *w[1:]))
        elif e[1].startswith("enter"):
            begun[e[3]] = at, e[2], e[3], e[1][6:]
        elif e[3] in begun:
            s = begun.pop(e[3])
            syncs.append((s[0], at, *s[1:]))
    return sorted(writes), sorted(syncs)


def commits(kept, pids, n=300, sectors=200):
    """Of a load's first store, the ordered one: its commits and its closing
    flush, a side at a time. A commit is an fdatasync of the process's first
    thread, from the first that hands over a write of `sectors` or more on."""
    writes, syncs = writes_and_syncs(kept)
    # What stood at the disk when each write was handed over.
    until, stood = ([], [], []), []
    for w in writes:
        for u in until:
            u[:] = [x for x in u if x > w[0]]
        s = w[2]
        stood.append((len(until[s]), len(until[1 - s]) if s < 2 else 0, len(until[2]) if s < 2 else 0))
        until[s].append(w[1])
    said, logs = [], []

    def told(of):
        ms = [1e3 * (w[1] - w[0]) for w, _ in of] or [0]
        return (
            f"{len(of)} asks, {sum(o[0] > 0 for _, o in of)} beside own (most {max([o[0] + 1 for _, o in of], default=0)}), "
            f"{sum(o[1] > 0 for _, o in of)} behind the other's, {sum(o[2] > 0 for _, o in of)} behind a third's, "
            f"{sum('F' in w[4][:1] for w, _ in of)} flushes, at the disk mean {statistics.fmean(ms):.3f} most {max(ms):.1f} ms"
        )

    for side in (0, 1):
        own = [(w, o) for w, o in zip(writes, stood) if w[2] == side]
        calls = [s for s in syncs if s[2] == side and s[3] == str(pids[side]) and s[4] == "fdatasync"]
        made, at = [], 0
        for s in calls:
            while at < len(own) and own[at][0][0] < s[0]:
                at += 1
            to = at
            while to < len(own) and own[to][0][0] <= s[1]:
                to += 1
            # From the first big one on, each is one: the kernel splits some.
            if made or any(w[6] >= sectors and w[3] == str(pids[side]) for w, _ in own[at:to]):
                made.append((s, own[at:to]))
        made = made[:n]
        if len(made) < 2:
            raise ValueError(f"{len(made)} commits of side {side}")
        start, end = made[0][0][0], made[-1][0][1]
        close = min((s[0] for s in calls if s[0] > end), default=end + 0.05)
        waits = [1e3 * (s[1] - s[0]) for s, _ in made]
        logs.append([max((w for w, _ in of), key=lambda w: w[6]) for _, of in made if of])
        said.append(
            f"{('base', 'head')[side]}: {len(made)} commits in {1e3 * (end - start):.0f} ms, wait mean {statistics.fmean(waits):.3f} "
            f"most {max(waits):.1f}, between them {(1e3 * (end - start) - sum(waits)) / len(made):.3f} ms, "
            f"{told([o for _, of in made for o in of])}; closing {1e3 * (close - end):.0f} ms, "
            f"{told([o for o in own if end < o[0][0] < close])}"
        )
    # Where a commit's write of one side and one of the other stood together.
    met, asked, served, j = 0, 0, 0, 0
    for h in logs[1]:
        while j < len(logs[0]) and logs[0][j][1] <= h[0]:
            j += 1
        if j < len(logs[0]) and logs[0][j][0] < h[1]:
            met += 1
            asked += logs[0][j][0] < h[0]
            served += logs[0][j][1] < h[1]
    return "; ".join(said) + f"; commits' writes met {met} times, the base's asked first in {asked} and done first in {served}"


def big_writes(kept, sectors=3000):
    """A reopening's writes of `sectors` or more, their ask and their end in
    ms from the first. Pieces of one write are one."""
    whole = []
    for w in writes_and_syncs(kept)[0]:
        if w[2] == 2:
            continue
        for v in whole[-8:]:
            if v[2] == w[2] and v[5] + v[6] == w[5] and w[0] - v[1] < 0.02:
                v[1], v[6] = max(v[1], w[1]), v[6] + w[6]
                break
        else:
            whole.append(list(w))
    big = [w for w in whole if w[6] >= sectors]
    if not big:
        raise ValueError("no big write")
    return "big writes: " + " ".join(
        f"{('base', 'head')[w[2]]} {1e3 * (w[0] - big[0][0]):.2f}-{1e3 * (w[1] - big[0][0]):.2f}" for w in big
    )


def syncs_of_the_host(times=((4096, 64), (4 << 20, 16))):
    """The mean fdatasync of 4 KB and of 4 MB appended, ms, where the stores will lie."""
    means = []
    for size, n in times:
        fd, path = tempfile.mkstemp(prefix="supdb-duet-sync-")
        try:
            block, spent = os.urandom(size), 0
            for _ in range(n):
                os.write(fd, block)
                at = time.perf_counter()
                os.fdatasync(fd)
                spent += time.perf_counter() - at
            means.append(1e3 * spent / n)
        finally:
            os.close(fd)
            os.unlink(path)
    return means


def run(bins, test, cpu, i, reps=REPS, pass_ms=PASS_MS):
    """One process of each of `bins` (base, head): {quantity: [log ratio]}, or
    a `LeftOut` for one that a side says it has no value for.

    Run `i` says which starts first, which takes which place, and where the
    blocks of both lie in memory (`duet::scatter`).
    """
    first, places = i % 2, (0, 1) if i // 2 % 2 else (1, 0)
    arm, passes, size = test.split(":")
    root = tempfile.mkdtemp(prefix="supdb-duet-")
    try:
        page = os.path.join(root, "page")
        with open(page, "wb") as f:
            f.write(bytes(4096))
        env = {k: v for k, v in os.environ.items() if not k.startswith(("SUPDB_", "BENCH_DUET"))}
        procs = [None, None]
        for side in (first, 1 - first):
            d = os.path.join(root, str(places[side]))
            os.makedirs(os.path.join(d, "tmp"))
            # Started by a path as long as the other's, since the length of its
            # own path moves nearly every block a process allocates.
            started = os.path.join(d, "bench")
            os.symlink(bins[side], started)
            args = [started, "run", "--scale", "quick", "--reps", str(reps)]
            args += ["--min-pass-ms", str(pass_ms), "--arms", arm, "--top", size]
            args += ["--bottom", size, "--passes", passes, "--out", d]
            with open(os.path.join(d, "err"), "wb") as err:
                procs[side] = subprocess.Popen(
                    ["taskset", "-c", str(cpu)] + args,
                    env=dict(
                        env,
                        TMPDIR=os.path.join(d, "tmp"),
                        BENCH_DUET=f"{page}:{places[side]}",
                        BENCH_DUET_RUN=str(i),
                    ),
                    stdout=subprocess.DEVNULL,
                    stderr=err,
                )
        ends = [p.wait() for p in procs]
        pids = [p.pid for p in procs]
        got, left = [], []
        for side, end in enumerate(ends):
            d = os.path.join(root, str(places[side]))
            if end:
                with open(os.path.join(d, "err"), errors="replace") as f:
                    raise DidNotRun(f"{test}: {('base', 'head')[side]} ended {end}: {f.read()[-1500:]}")
            rows = glob.glob(os.path.join(d, "**", "*.json"), recursive=True)
            rows = [json.load(open(r)) for r in rows]
            ms = [m for r in rows for m in r["measurements"]]
            said = [LEFT_OUT.match(why) for r in rows for who, why in r.get("left_out", ()) if who == arm]
            left.append({m[1]: m[2] for m in said if m})
            of = {quantity(m): m["samples"] for m in ms if m["arm"] == arm and judged(quantity(m))}
            # The CPU of a load that only makes the test's store is another test's.
            timed = {q.split()[0] for q in of if RATE.search(q)}
            got.append({q: v for q, v in of.items() if not CPU.search(q) or q.split()[0] in timed})
        SAID.clear()
        SAID.update(pids=pids, first=first, place1=places.index(1), got=[dict(g) for g in got])
        # What one side's suite does not record is judged on neither, and
        # `perf` says so; what one side has no value for is no ratio.
        out = {}
        for q in got[0].keys() ^ got[1].keys():
            lacks = int(q in got[0])
            if q in left[lacks]:
                out[q] = LeftOut(lacks, left[lacks][q])
            if CPU.search(q) or q in left[lacks]:
                got[0].pop(q, None), got[1].pop(q, None)
        if got[0].keys() != got[1].keys() or not got[0]:
            raise DidNotRun(f"{test}: the two builds measured {sorted(got[0])} and {sorted(got[1])}")
        for q in sorted(got[0]):
            b, h = got[0][q], got[1][q]
            if len(b) != len(h) or not b:
                raise DidNotRun(f"{test}: {q}: {len(b)} reps against {len(h)}")
            if COUNTS.search(q):
                # Fewer is better, and none on either side is none.
                out[q] = [0.0 if x == y else math.log(max(x, 1e-9) / max(y, 1e-9)) for x, y in zip(b, h)]
            elif min(b) > 0 and min(h) > 0:
                out[q] = [math.log(x / y if lower(q) else y / x) for x, y in zip(b, h)]
            else:
                raise DidNotRun(f"{test}: {q}: a rate or a time of nothing")
        return out
    finally:
        shutil.rmtree(root, ignore_errors=True)


def flipped(runs):
    """How often runs as far below nothing as these come of one build.

    Which side of a run is the base is then a coin's to say, so each ratio is
    as likely its negative, and this is the share of every choice of signs
    whose sum is as low. It asks nothing of the ratios' shape: two sides that
    wait on one device part by a quarter, either way, and Student's t took
    eight such runs that fell alike, one time in 256, for a certainty.
    """
    unit = max(map(abs, runs)) / 200
    if not unit:
        return 1.0
    units = [round(x / unit) for x in runs]
    ways = {0: 1}
    for u in units:
        after = collections.Counter()
        for at, n in ways.items():
            after[at + u] += n
            after[at - u] += n
        ways = after
    return sum(n for at, n in ways.items() if at <= sum(units)) / 2 ** len(units)


def look(runs):
    """Student's t of the last look that many runs came to: a rate that a run
    did not measure is judged by the fewer."""
    return LOOKS[max(n for n in LOOKS if n <= len(runs))]


def verdict(q, runs, of=0):
    """`slower`, `clear` or None (not settled) from a mean log ratio a run, of
    `of` runs made: what half of them or more did not measure is not settled."""
    if 2 * len(runs) <= of:
        return None
    mean = statistics.fmean(runs)
    if COUNTS.search(q):
        # No run grew by a hundredth, or as many did not as did.
        if min(runs) >= -0.01 or statistics.median(runs) >= -0.01:
            return "clear"
        # One that is not the same at every run has to be more by the signs.
        return "slower" if max(runs) - min(runs) < 0.002 or flipped(runs) < CHANCE else None
    if len(runs) < min(LOOKS):
        return None
    slow, clear = look(runs)
    off = max(statistics.stdev(runs), SPREAD) / math.sqrt(len(runs))
    if mean <= -LEAST and mean + slow * off < 0 and flipped(runs) < CHANCE:
        return "slower"
    return "clear" if mean - clear * off > -margin(q) else None


def loss(log):
    """What a rate `log` lower in logs has lost, in percent."""
    return 100 * (1 - math.exp(-log))


def shapes(runs):
    """The shapes `runs` fall into, [(how many, their mean)], the lowest first;
    none where they are of one.

    Runs are of two shapes or more where the narrowest gap between two shapes
    is wider than the widest shape. A shape has an eighth of the runs or more,
    and what lies in none is as many at the most.
    """
    xs, few = sorted(runs), max(2, math.ceil(len(runs) / 8))
    gaps = sorted(range(1, len(xs)), key=lambda i: xs[i - 1] - xs[i])
    best = []
    for n in range(1, len(gaps) + 1):
        ends = [0, *sorted(gaps[:n]), len(xs)]
        parts = [xs[a:b] for a, b in zip(ends, ends[1:])]
        least = xs[gaps[n - 1]] - xs[gaps[n - 1] - 1]
        whole = [p for p in parts if len(p) >= few]
        if least > max(p[-1] - p[0] for p in parts) and len(whole) > max(1, len(best)):
            if len(xs) - sum(map(len, whole)) <= few:
                best = whole
    return [(len(p), statistics.fmean(p)) for p in best]


def ruled_out(q, runs):
    """The least loss that `runs` rule out, in logs: the far end of the interval
    `verdict` calls clear by. None for a count, which is judged by its signs.
    """
    if COUNTS.search(q):
        return None
    if len(runs) < min(LOOKS):
        return None
    clear = look(runs)[1]
    off = max(statistics.stdev(runs), SPREAD) / math.sqrt(len(runs))
    return clear * off - statistics.fmean(runs)


def again(sample, slow, over=lambda: False):
    """The second sitting: {quantity: (mean, runs)} of `slow` slower there too,
    and those of them it did not measure in more than half its runs.
    Each is judged to its end, or to the next look past the clock (`over`) once
    one has failed."""
    got = {q: [] for q in slow}
    left, held = set(slow), {}
    for i in range(max(LOOKS)):
        # From the other end of the orders than the first.
        pairs = sample(i + max(LOOKS) // 2)
        for q in left & pairs.keys():
            if pairs[q]:
                got[q].append(statistics.fmean(pairs[q]))
        if i + 1 in LOOKS:
            for q in sorted(left):
                if 2 * len(got[q]) <= i + 1:
                    continue
                exact = COUNTS.search(q) and max(got[q]) < -0.01
                if exact or (statistics.fmean(got[q]) <= -LEAST / 2 and flipped(got[q]) < AGAIN):
                    held[q] = statistics.fmean(got[q]), len(got[q])
                if q in held or verdict(q, got[q], i + 1) == "clear":
                    left.discard(q)
            if not left or (held and over()):
                break
    thin = {q for q in left if 2 * len(got[q]) <= i + 1}
    return held, thin


class Lengths:
    """How long a run of each test took, and what fits in the clock.

    A test not begun is taken to be as long as its arm's same pass at a smaller
    size, by the quickest run of each, so that one slow run turns no test away.
    Of any other nothing is known until a run of it.
    """

    def __init__(self, left):
        self.left, self.took = left, {}

    def ran(self, test, seconds):
        name, size = test.rsplit(":", 1)
        key = name, int(size)
        self.took[key] = min(self.took.get(key, seconds), seconds)

    def fits(self, test, had=0):
        """Whether the next look, `had` of its runs made, may come in time.

        A run begun before the clock ends is finished, so its last one need
        only begin.
        """
        name, size = test.rsplit(":", 1)
        known = [s for (p, n), s in self.took.items() if p == name and n <= int(size)]
        look = next(n for n in LOOKS if n > had)
        return not known or max(known) * (look - had - 1) < self.left()


def settle(sample, over, cpu=False, hopeless=lambda made: False):
    """Runs `sample(i)` until every quantity has its verdict or `over()`.

    ({quantity: (verdict, mean, runs, what they rule out)}, whether the clock cut it, or None where
    it was `hopeless` after that many runs, before its next look). One rate
    slower ends nothing: it may read level in the second sitting, and another
    that loses has its verdict from this one alone. The CPU's verdict is `read`
    where it is no load's and `cpu` does not ask for one: it ends nothing, holds
    up nothing and fails nothing.
    """
    got, said = {}, {}
    for i in range(max(LOOKS)):
        if over():
            return said, True
        for q, pairs in sample(i).items():
            got.setdefault(q, []).extend([statistics.fmean(pairs)] if pairs else [])
        if i + 1 in LOOKS:
            for q, runs in got.items():
                mean = statistics.fmean(runs) if runs else math.nan
                if CPU.search(q) and not cpu and not LOADS_CPU.search(q):
                    said[q] = ("read", mean, len(runs), None)
                elif said.get(q, (None,))[0] is None:
                    said[q] = (verdict(q, runs, i + 1), mean, len(runs), ruled_out(q, runs))
            if all(v[0] for v in said.values()):
                break
        if i + 1 < max(LOOKS) and hopeless(i + 1):
            # With a rate slower the test has a verdict, and is not passed over.
            return said, False if any(v[0] == "slower" for v in said.values()) else None
    return said, False


FAILED = "perf: slower"


def failed_lately():
    """The tests GitHub's last failed runs named, the latest first."""

    def ask(path, jq):
        p = subprocess.run(["gh", "api", path, "--jq", jq], capture_output=True, text=True, timeout=60)
        if p.returncode:
            raise OSError(p.stderr.strip()[:200])
        return p.stdout.split("\n")[:-1]

    repo = os.environ.get("GITHUB_REPOSITORY")
    try:
        if not repo:
            url = subprocess.run(["git", "remote", "get-url", "origin"], capture_output=True, text=True).stdout
            m = re.search(r"([\w.-]+/[\w.-]+?)(?:\.git)?/?\s*$", url)
            if not m:
                raise OSError("no origin to ask")
            repo = m.group(1)
        want = '.workflow_runs[] | select(.name == "ci" or .name == "main") | .id'
        jobs = '.jobs[] | select(.conclusion == "failure" and (.name | contains("perf"))) | .id'
        notes = f'.[] | select(.title == "{FAILED}") | .message'

        def named(run_id):
            return [
                n.split()[0]
                for job in ask(f"repos/{repo}/actions/runs/{run_id}/jobs?per_page=100", jobs)
                for n in ask(f"repos/{repo}/check-runs/{job}/annotations", notes)
                if n.split()
            ]

        # The latest first, as GitHub lists them and `map` keeps them.
        runs = ask(f"repos/{repo}/actions/runs?status=failure&per_page=40", want)
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            return [test for tests in pool.map(named, runs) for test in tests]
    except (OSError, subprocess.TimeoutExpired) as e:
        print(f"perf: GitHub was not asked what failed last ({e}); the order starts at the seed")
        return []


def seed():
    with open(beside("duet-seed.txt")) as f:
        return [line.split()[0] for line in f if line.strip() and not line.startswith("#")]


def beside(name):
    return os.path.join(os.path.dirname(os.path.abspath(__file__)), name)


Loss = collections.namedtuple("Loss", "test rate log said")


def losses(text, spent="", passes=PASSES):
    """The losses `text` declares, less the lines `spent` has: slower.txt's."""
    out, old = [], set(spent.splitlines())
    for line in text.splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        cols = [c.strip() for c in line.split("\t")]
        if len(cols) != 4 or not all(cols):
            raise DidNotRun(f"slower.txt: not a test, a rate, a loss and a reason, with tabs between: {line!r}")
        test, rate, loss, _ = cols
        if test.count(":") != 2 or test.split(":")[1] not in passes:
            raise DidNotRun(f"slower.txt: {test} is no ARM:PASS:SIZE, its pass one of {' '.join(passes)}")
        m = re.fullmatch(r"-(\d+(?:\.\d+)?)%", loss)
        if not m or not 0 < float(m.group(1)) < 100:
            raise DidNotRun(f"slower.txt: {loss} is no loss as perf prints one, such as -5.2%")
        if line not in old:
            out.append(Loss(test, rate, math.log(1 - float(m.group(1)) / 100), " ".join(cols)))
    return out


def meant(declared, test, q):
    """The declared losses of a test's rate."""
    return [d for d in declared if fnmatch.fnmatchcase(test, d.test) and fnmatch.fnmatchcase(q, d.rate)]


def roster(text):
    """The engine's arms of a row, from the source of the suite."""
    m = re.search(r"macro_rules! roster \{(.*?)\npub const ARMS_EVERYWHERE[^\n]*", text, re.S)
    arms = re.findall(r'"(supdb[\w-]*)"', m.group(0)) if m else []
    if not arms:
        raise DidNotRun("src/engines.rs has no roster to read the head's arms from")
    return list(dict.fromkeys(arms))


def shared(plan, asked, ours, theirs):
    """The tests both suites have, and the head's alone, each side's own said.

    `plan` is every test of the base's suite as it is built here, which may
    lack an arm of its roster; `ours` and `theirs` are passes and arms.
    """
    sides = list(zip(ours, theirs))
    alone = [x for us, them in sides for x in us if x not in them]
    more = [x for us, them in sides for x in them if x not in us]
    if more:
        print(f"perf: in the base's suite alone, and not run: {' '.join(more)}")
    if alone:
        print(f"perf: no base to compare with: {' '.join(alone)}")

    def of(test, names):
        return not set(test.split(":")[:2]).isdisjoint(names)

    # An arm asked for by name may be on neither roster.
    rungs = dict.fromkeys(t.split(":")[2] for t in plan)
    mine = asked or [f"{a}:{p}:{s}" for s in rungs for p in ours[0] for a in ours[1]]
    new = [t for t in mine if of(t, alone)]
    tests = [t for t in mine if t not in new] if asked else [t for t in plan if not of(t, more)]
    if not tests:
        raise DidNotRun("no test is in both suites")
    return tests, new


def every_test(binary, passes=PASSES):
    with tempfile.TemporaryDirectory() as d:
        p = subprocess.run(
            [binary, "run", "--scale", "quick", "--print-plan", "--out", d], capture_output=True, text=True
        )
    said = dict(line.split(" ", 1) for line in p.stdout.splitlines() if " " in line)
    if p.returncode or "arms" not in said or "rungs" not in said:
        raise DidNotRun(f"{binary} printed no plan: {p.stderr[-500:]}")
    arms = [a for a in said["arms"].split(",") if a.startswith("supdb")]
    return [f"{a}:{p}:{s}" for s in sorted(said["rungs"].split(","), key=int) for p in passes for a in arms]


def in_order(tests, *firsts):
    known = set(tests)
    return list(dict.fromkeys([t for ts in firsts for t in ts if t in known] + tests))


def percent(x):
    return f"{(math.exp(x) - 1) * 100:+.1f}%"


def perf(a, sample=run, pause=time.sleep):
    """The verdict: `run`'s, each test in the order, second sittings between."""
    for test in a.tests:
        if not re.fullmatch(r"[^:]+:[^:]+:\d+", test):
            raise DidNotRun(f"{test} is no ARM:PASS:SIZE")
    new = []
    if a.suite:
        with open(beside("../src/engines.rs")) as f:
            arms = roster(f.read())
        theirs = a.suite.PASSES, a.suite.ARMS
        tests, new = shared(every_test(build(a.head, 0), theirs[0]), a.tests, (PASSES, arms), theirs)
    else:
        tests = a.tests or every_test(build(a.head, 0))
    for d in a.declared:
        if not a.tests and not fnmatch.filter(tests + new, d.test):
            raise DidNotRun(f"slower.txt: {d.test} names no test")
    if a.shard:
        # Taken before the order, which asks GitHub: machines told different
        # things there would share out different lists, and miss a test.
        i, n = map(int, a.shard.split("/"))
        if not 1 <= i <= n:
            raise DidNotRun(f"no shard {a.shard}")
        tests = tests[i - 1 :: n]
    lately = []
    if not a.tests:
        lately = failed_lately()
        tests = in_order(tests, lately, seed())
    trace = Trace() if sample is run else None
    if sample is run:
        print("host: before the first run " + disk(), flush=True)
    began = time.time()

    def left():
        return math.inf if a.seconds is None else began + a.seconds - time.time()

    def over():
        return left() <= 0

    lengths = Lengths(left)

    def allowed(test, q):
        return sum(d.log for d in meant(a.declared, test, q))

    # The runs in which one side alone had no value for a cell: which side,
    # and what it said.
    alone = {}

    def runs_of(test, ran):
        # Against a base slower by what the change declares. `ran` is given
        # each rate's runs in their order.
        def pairs(i):
            at, before = time.time(), disk()
            SAID.clear()
            if trace:
                trace.start()
            got = sample([build(a.base, i), build(a.head, i)], test, a.cpu, i)
            if SAID:
                side = ("base", "head")
                cells = "; ".join(
                    f"{q} base {statistics.fmean(SAID['got'][0][q]):.6g} head {statistics.fmean(SAID['got'][1][q]):.6g}"
                    for q in sorted(SAID["got"][0].keys() & SAID["got"][1].keys())
                    if re.search(r" (ops_per_s|open_ms|commit_p99_us)$", q)
                )
                order = trace.stop(i, test, SAID)
                print(
                    f"run {i} of {test} at {at - began:.1f} s for {time.time() - at:.1f}: "
                    f"first {side[SAID['first']]}, place 1 {side[SAID['place1']]}; {before}; {cells}; {order}",
                    flush=True,
                )
            lengths.ran(test, time.time() - at)
            for q, xs in got.items():
                if isinstance(xs, LeftOut):
                    alone.setdefault((test, q), []).append((xs.side, xs.why))
                else:
                    ran.setdefault(q, []).append(statistics.fmean(xs))
            return {q: [x - allowed(test, q) for x in xs] for q, xs in got.items()}

        return pairs

    def by_run(ran, slow):
        # A mean does not say whether every run lost a little or some lost
        # much, nor whether a side lost where it went first (`run`), and a
        # hosted machine keeps no more than its log.
        for q in slow:
            print(f"{'':11} {q} by run: {' '.join(map(percent, ran[q]))}", flush=True)

    # What each declared loss came to: its rates' own, as measured.
    came = {d: [] for d in a.declared}

    def shown(test, q, m):
        own = allowed(test, q)
        if math.isnan(m):
            return "not measured"
        return percent(m + own) + (f" of {percent(own)} declared" if own else "")

    done, slower, once, unsettled, cut = [], [], [], [], None
    passed = []
    bare = []
    owed = []
    # Slower in one sitting, and not measured in the next.
    unheld = []

    def sit_again():
        since, test, slow = owed.pop(0)
        pause(max(0, since + a.gap - time.time()))
        at, ran = time.time(), {}
        held, thin = again(runs_of(test, ran), slow, over)
        slower.extend((test, q, v) for q, v in held.items())
        unheld.extend((test, q) for q in sorted(thin))
        if not held and not thin:
            once.append((test, slow))
        cells = ", ".join(f"{q} {shown(test, q, m)} over {n} runs" for q, (m, n) in held.items())
        cells = ", ".join(filter(None, [cells, *(f"{q} not measured" for q in sorted(thin))]))
        word = "SLOWER" if held else "DID NOT RUN" if thin else "not again"
        print(f"{word:11} {test}  second sitting, {time.time() - at:.0f} s: {cells or 'level'}", flush=True)
        by_run(ran, [q for q in slow if q in ran])

    for n, test in enumerate(tests):
        # A test is passed over for one that may fit, and never for none.
        others = lambda: any(lengths.fits(t) for t in tests[n + 1 :])
        while owed and time.time() - owed[0][0] >= a.gap:
            sit_again()
        if n and over():
            break
        if not lengths.fits(test) and others():
            passed.append(test)
            continue
        at, ran = time.time(), {}
        # The first is carried to its end, a verdict or its last run: whether a
        # run measured anything is then not the machine's speed to say.
        ends = over if n else lambda: False
        hopeless = lambda made: bool(n) and not over() and not lengths.fits(test, made) and others()
        said, stopped = settle(runs_of(test, ran), ends, a.judge_cpu, hopeless)
        if stopped is None:
            passed.append(test)
            continue
        # A rate already settled as slower when the clock stopped is slower.
        slow = [(q, v) for q, v in said.items() if v[0] == "slower"]
        if slow:
            owed.append((time.time(), test, [q for q, _ in slow]))
        if stopped and not slow:
            cut = test
            break
        done.append(test)
        spun = {q.split()[0] for q in said if CPU.search(q)}
        rates = {q.split()[0] for q in said if RATE.search(q)}
        if any(w not in spun and judged(w + " cpu_us_per_op") for w in rates):
            bare.append(test)
        unsettled += [(test, q, v, shapes(ran.get(q, []))) for q, v in said.items() if v[0] is None]
        word = "slower?" if slow else "ok" if all(v[0] for v in said.values()) else "not settled"
        cells = ", ".join(f"{q} {shown(test, q, m)}" for q, (_, m, *_) in said.items())
        for q, (_, m, n_runs, _) in said.items():
            for d in meant(a.declared, test, q) if n_runs else ():
                came[d].append(m + allowed(test, q))
        runs = max(v[2] for v in said.values())
        print(f"{word:11} {test}  {runs} runs, {time.time() - at:.0f} s: {cells}", flush=True)
        by_run(ran, [q for q, _ in slow])
    # Past the clock only while no test has failed: the verdict is in then.
    while owed and not (slower and over()):
        sit_again()
    if sample is run:
        # After the last test: before the first it would empty the disk's queue.
        print("host: mean fdatasync %.3f ms of 4 KB, %.3f ms of 4 MB" % tuple(syncs_of_the_host()), flush=True)
    print(f"\nperf: {len(done)} of {len(tests)} tests in {(time.time() - began) / 60:.1f} min, {len(slower)} rates slower")
    if bare:
        print(
            f"perf: no cpu_us_per_op beside the rates of {len(bare)} tests, {bare[0]} the first: "
            "the suite of a side does not record it"
        )
    if cut:
        print(f"perf: the clock cut {cut}, which has no verdict")
    # The rest had no turn. One that failed a run lately is named, since a
    # green verdict beside it is none of it.
    if passed:
        print(f"perf: too long for what was left of the clock, and have no verdict: {' '.join(passed)}")
    none = [t for t in tests if t not in done]
    waiting = [t for t in none if t != cut and t not in passed]
    if waiting:
        print(f"perf: the clock ended before {len(waiting)} tests began, which have no verdict")
    for test in [t for t in none if t in lately]:
        print(f"perf: NO VERDICT, and it failed a run lately: {test}")
        if os.environ.get("GITHUB_ACTIONS"):
            print(f"::warning title=perf: no verdict::{test} failed a run lately, and the clock left it none")
    # Cells one build has no value for, run after run, where the other has one.
    lost = []
    for test, q, (_, m, n, out), of in unsettled:
        # Rounded up, so that it claims no more than the runs say.
        rest = f"one of {math.ceil(10 * loss(out)) / 10:.1f}% is" if out is not None else "nor any other"
        past = " past the declared" if allowed(test, q) else ""
        print(
            f"perf: not settled after {n} runs, a loss of {loss(margin(q)):.0f}%{past} not ruled out, {rest}: "
            f"{test} {q} {shown(test, q, m)}"
        )
        if of:
            said = ", ".join(f"{k} runs about {percent(x)}" for k, x in of)
            print(f"{'':11} {q} is of {len(of)} shapes: {said}")
        said = alone.get((test, q), [])
        sides = [side for side, _ in said]
        if sides:
            n_of = [sides.count(side) for side in (0, 1)]
            print(f"{'':11} {q} had no value on one side alone: the base's in {n_of[0]} runs, the head's in {n_of[1]}")
            for side, why in sorted(set(said)):
                print(f"{'':11} {q}: {('the base', 'the head')[side]} in {said.count((side, why))} runs, {why}")
            # Which side it is, is a coin's to say where the two are alike.
            if min(flipped([sign * (2 * side - 1) for side in sides]) for sign in (1, -1)) < CHANCE:
                lost.append((test, q, ("base", "head")[n_of[1] > n_of[0]]))
    for test, slow in once:
        print(f"perf: slower in one sitting and not in the next: {test} {', '.join(slow)}")
    for _, test, slow in owed:
        print(f"perf: slower in its one sitting, the clock spent: {test} {', '.join(slow)}")
    for d, got in came.items():
        most = f"{percent(min(got))} at the most, over {len(got)} rates" if got else "not measured"
        print(f"perf: declared {d.said}: {most}")
        if os.environ.get("GITHUB_ACTIONS"):
            print(f"::notice title=perf: a loss declared::{d.said}: {most}")
    slower.sort(key=lambda s: s[2][0])
    for test, q, (m, n) in slower:
        print(f"perf: SLOWER {test} {q} {shown(test, q, m)} over {n} runs")
        if os.environ.get("GITHUB_ACTIONS"):
            print(f"::error title={FAILED}::{test} {q} {shown(test, q, m)}")
    if slower:
        print("perf: a loss that was chosen is declared in bench/scripts/slower.txt, tabs between:")
        for test, q, (m, _) in slower:
            print(f"{test}\t{q}\t{percent(m)}\tWHY")
    if not done:
        print("perf: judged nothing: no test came to its end", file=sys.stderr)
        return 2
    if slower:
        return 1
    for test, q in unheld:
        print(f"perf: slower in one sitting and not measured in the next: {test} {q}", file=sys.stderr)
    for test, q, side in lost:
        print(f"perf: the {side} alone has no value, run after run: {test} {q}", file=sys.stderr)
    if unheld or lost:
        return 2
    # Last, so that a green run is read by what it judged.
    # Every test is one of the three: what the clock gave no end, cut in its
    # runs, passed over or not begun, is counted by what it lacks.
    open_ones = len({t for t, *_ in unsettled})
    print(
        f"perf: green: of {len(tests)} tests {len(done) - open_ones} settled, "
        f"{open_ones} ended unsettled, {len(none)} cut by the clock"
    )
    return 0


def collect(a):
    with open(a.out, "a") as out:
        for i in range(a.start, a.start + a.runs):
            for test in a.tests:
                began = time.time()
                got = run([build(a.base, i), build(a.head, i)], test, a.cpu, i)
                line = {"test": test, "run": i, "secs": round(time.time() - began, 2), "pairs": got}
                out.write(json.dumps(line) + "\n")
                out.flush()
    return 0


def chances(times=1000):
    """What a first sitting says of a count that grew by `grew`, with runs
    that part by `spread`: the share of `times` sittings for each verdict."""
    rng = random.Random(1)
    print("spread  grew   slower  clear  not settled")
    for spread in (0.01, 0.03, 0.1):
        for grew in (spread / 2, spread, 2 * spread):
            said = collections.Counter()
            for _ in range(times):
                got, _ = settle(lambda i: {"load handed_bytes_per_byte": [rng.gauss(-grew, spread)]}, lambda: False)
                said[got["load handed_bytes_per_byte"][0]] += 1
            row = "  ".join(f"{said[v] / times:6.1%}" for v in ("slower", "clear", None))
            print(f"{spread:6.1%} {grew:5.1%}  {row}")


def settled_in(pairs):
    """The runs a test whose every run is `pairs`' takes to settle."""
    ran = []
    settle(lambda i: ran.append(i) or pairs(), lambda: False)
    return len(ran)


def self_test():
    rng = random.Random(1)

    def noise(shift, sd):
        return lambda i: {"scan entries_per_s": [rng.gauss(shift, sd)]}

    def of(shift, sd, n=200):
        return [settle(noise(shift, sd), lambda: False)[0]["scan entries_per_s"][0] for _ in range(n)]

    # A build against itself at the runners' noise, and one 5% slower.
    assert of(0.0, 0.02).count("slower") == 0
    assert of(0.0, 0.02).count("clear") == 200
    assert of(-0.05, 0.02).count("slower") >= 195
    # Under LEAST is not slower however sure, and noise alone settles nothing.
    assert "slower" not in of(-0.01, 0.001)
    assert of(0.0, 0.5).count(None) >= 170
    # Two sides that part by a quarter, either way, however the runs fall.
    assert verdict("load ops_per_s", [-0.25, -0.24] * 4) is None
    assert verdict("load ops_per_s", [-0.25, -0.24] * 9) == "slower"
    assert verdict("load ops_per_s", [0.25] + [-0.25] * 17) is None
    assert flipped([-0.25] * 8) == 1 / 256 and flipped([-0.1, 0.1]) == 0.75
    coin = lambda i: {"load ops_per_s": [rng.choice((-0.25, 0.25)) + rng.gauss(0, 0.02)]}
    assert "slower" not in [settle(coin, lambda: False)[0]["load ops_per_s"][0] for _ in range(2000)]
    # A count of one more in a hundred is the change's; the same is not.
    assert verdict("load handed_bytes_per_byte", [-0.02] * 8) == "slower"
    assert verdict("recover replayed_log_bytes", [-0.02, -0.5] * 4) is None
    assert verdict("recover replayed_log_bytes", [-0.02, -0.5] * 9) == "slower"
    assert verdict("load handed_bytes_per_byte", [0.0] * 8) == "clear"
    # One that grew at most runs is not clear for the run it did not, and is
    # the change's once its runs are enough to say so; a level middle is clear.
    assert verdict("load handed_bytes_per_byte", [0.0, -0.02, -0.02, -0.02, -0.02]) is None
    assert verdict("load handed_bytes_per_byte", [0.0] + [-0.02] * 39) == "slower"
    assert verdict("load handed_bytes_per_byte", [0.0] * 5 + [-0.02] * 3) == "clear"
    assert verdict("load handed_bytes_per_byte", [-0.005, -0.009] * 4) == "clear"
    # One that half the runs or more did not measure has no verdict, in either
    # sitting, and the second says so of it.
    kept = "snapshot-hold kept_disk_bytes_per_byte"

    def at(some):
        return lambda i: {"scan entries_per_s": [0.0]} | ({kept: [-0.1]} if i % max(LOOKS) in some else {})

    for some, first, second in (({0}, None, {}), (range(4), None, {}), (range(max(LOOKS)), "slower", {kept: (-0.1, 8)})):
        assert settle(at(some), lambda: False)[0][kept][0] == first, some
        rests = {(i + max(LOOKS) // 2) % max(LOOKS) for i in some}
        got, thin = again(at(rests), [kept])
        assert thin == (set() if second else {kept}), (some, thin)
        assert {q: (round(m, 9), n) for q, (m, n) in got.items()} == second, (some, got)
    assert again(at(()), [kept]) == ({}, {kept})
    # Half the runs is not more than half, and a rate measured at every one and
    # not settled was measured.
    halves = lambda i: {kept: [0.02 if i % 4 else -0.1]} if i % 2 else {}
    assert again(halves, [kept]) == ({}, {kept})
    assert again(lambda i: {"a ops_per_s": [0.5 * (-1) ** i]}, ["a ops_per_s"]) == ({}, set())
    # A rate some runs lack is judged by those that have it.
    assert [look([0.0] * n) for n in (18, 24, 27)] == [LOOKS[18], LOOKS[18], LOOKS[27]]
    some = lambda i: {"a ops_per_s": [0.0]} | ({"b ops_per_s": [-0.1 + i % 2 / 100]} if i % 10 else {})
    assert settle(some, lambda: False)[0]["b ops_per_s"][::2] == ("slower", 24)
    assert not verdict("a ops_per_s", [-0.1] * 7, 8) and ruled_out("a ops_per_s", [-0.1] * 7) is None
    # Every rate slower in both sittings is named, the slowest to say so too;
    # past the clock the first to fail ends it.
    mixed = lambda i: {"a ops_per_s": [-0.1], "b ops_per_s": [0.02 if i % 40 in range(20, 23) else -0.1], "c ops_per_s": [0.0]}
    assert sorted(again(mixed, ["a ops_per_s", "b ops_per_s", "c ops_per_s"])[0]) == ["a ops_per_s", "b ops_per_s"]
    assert list(again(mixed, ["a ops_per_s", "b ops_per_s", "c ops_per_s"], lambda: True)[0]) == ["a ops_per_s"]
    # Runs of two shapes and of three, a stray one beside them, and of one.
    drawn = lambda *at: [x + rng.gauss(0, 0.005) for x in at]
    assert [n for n, _ in shapes(drawn(*[-0.3] * 13, *[0.0] * 27))] == [13, 27]
    assert [n for n, _ in shapes(drawn(*[-0.3] * 9, *[0.0] * 20, *[0.3] * 10, 2.0))] == [9, 20, 10]
    assert shapes([0.0, -0.02] * 20) == [(20, -0.02), (20, 0.0)]
    assert [n for n, _ in shapes([0.0] * 9 + [0.3] * 9 + [2.0] * 9)] == [9, 9, 9]
    # Three runs of forty are no shape, nor two where a third lie in none.
    assert not shapes([-0.3] * 3 + [0.0] * 37) and not shapes([-9.0] * 8 + [9.0] * 8 + list(range(8)))
    assert not shapes([]) and not shapes([0.0] * 40) and not shapes([0.0] * 38 + [-0.3, 0.3])
    assert not any(shapes([rng.gauss(0, 0.1) for _ in range(40)]) for _ in range(500))
    # The CPU of every thread is taken, and has a rate's rule where it is judged.
    assert judged("scan cpu_us_per_op") and judged("scan cpu_us_per_op_3t")
    assert not judged("beside-rewrite cpu_us_per_op") and not judged("lag-burst cpu_us_per_op_upd1pct")
    assert verdict("scan cpu_us_per_op", [-0.05, -0.052] * 9) == "slower"
    assert judged("scan-lag entries_per_s_upd1pct") and not judged("scan-lag updates_per_s_upd1pct")
    assert judged("beside-rewrite updates_per_s") and not judged("beside-rewrite reads_per_s")
    # An open and a load's tail are times: more of one is a loss, and what is
    # ruled out before one is settled is its own.
    opened = "recover-shuffled open_ms"
    assert all(judged(q) and lower(q) for q in (opened, "load-put commit_p99_us", "load-shuffled commit_p99_us"))
    assert not any(judged(q) for q in ("beside-rewrite commit_p99_us", "recover first_read_us", "recover cold_open_ms"))
    assert judged("load ops_per_s") and not lower("load ops_per_s")
    assert verdict(opened, [-0.05, 0.05] * 6) == "clear" and verdict("scan entries_per_s", [-0.05, 0.05] * 6) is None
    assert verdict(opened, [-0.2, -0.1] * 9) == "slower"
    # The suite's passes, each timed or left out with its reason.
    with open(beside("../src/run.rs")) as f:
        rs = f.read()
    names = re.search(r"pub const NAMES: \[&'static str; \d+\] = \[(.*?)\];", rs, re.S).group(1)
    names = [n.strip() for n in names.split(",") if n.strip()]

    def constant(name):
        # A name of run.rs's own, or of the module it is taken from.
        module, _, name = name.rpartition("::")
        with open(beside(f"../src/{module or 'run'}.rs")) as f:
            return re.search(rf'pub const {name}: &str = "(.*?)";', f.read()).group(1)

    names = [n[1:-1] if n[0] == '"' else constant(n) for n in names]
    assert not set(PASSES) & set(UNTIMED)
    # How a row says it has no value for a cell, as `LEFT_OUT` reads it.
    assert '"{SNAPSHOT_HOLD} {q}"' in rs and '"{cell} at {size}, rep {rep}: {why}"' in rs
    assert LEFT_OUT.match(f"{kept} at 10000, rep 1: the snapshot kept less than nothing").groups() == (
        kept,
        "the snapshot kept less than nothing",
    )
    assert sorted(names) == sorted([*PASSES, *UNTIMED]), f"the suite's passes and the duet's: {names}"
    with open(beside("../src/engines.rs")) as f:
        assert {"supdb", "supdb-nosync", "supdb-ingest", "supdb-heldnoframes"} <= set(roster(f.read()))
    try:
        roster("no roster")
        raise AssertionError("a source with no roster was read as one")
    except DidNotRun:
        pass
    # The names of a base's suite are judged as that suite judges them: a
    # reader beside the rewrite it calls `beside`, a count it calls held.
    old = types.SimpleNamespace(
        RATE=RATE,
        UNPAIRED=re.compile(r"^scan-lag updates_per_s|^(beside|multi) reads_per_s"),
        COUNTS=re.compile(r"^snapshot-hold held_disk_bytes_per_byte$"),
    )
    left, held = "beside reads_per_s", "snapshot-hold held_disk_bytes_per_byte"
    assert judged(left) and not judged(held)
    with speaking(old):
        assert not judged(left) and judged(held) and lower(held)
        assert not judged("beside-rewrite reads_per_s") and judged("recover open_ms")
        assert all(judged(q) for q in ("ycsbs-A ops_per_s", "scan-lag entries_per_s_lag10pct", "beside updates_per_s"))
    assert judged(left) and not judged(held)
    # A total over as many loads as the run made, and the device's own.
    assert not judged("load secs") and not judged("load commits")
    assert not judged("load device_bytes_per_byte")
    assert in_order(["a", "b", "c"], ["c", "gone"], ["b", "c"]) == ["c", "b", "a"]

    seeds = seed()
    assert seeds and len(set(seeds)) == len(seeds)
    assert all(re.fullmatch(r"supdb[\w-]*:[\w-]+:\d+", s) and s.split(":")[1] in PASSES for s in seeds)
    # The losses that are meant: the file's own lines, those the base has
    # already, and each way to write one wrong.
    with open(beside("slower.txt")) as f:
        losses(f.read())
    line = "supdb*:scan:*\tscan entries_*\t-5.0%\tits blocks checked"
    (five_off,) = losses("# a comment\n\n" + line)
    assert math.isclose(five_off.log, math.log(0.95))
    assert losses(line, spent="# other\n" + line) == [] and losses(line, spent=line + " twice") == [five_off]
    assert meant([five_off], "supdb-ingest:scan:30000", "scan entries_per_s") == [five_off]
    assert not meant([five_off], "supdb:lag:30000", "scan entries_per_s")
    assert not meant([five_off], "supdb:scan:30000", "scan ops_per_s")
    for wrong in (
        line.replace("\t", " "),
        line.rsplit("\t", 1)[0] + "\t",
        line.replace(":scan:", ":*:"),
        line.replace("-5.0%", "5.0"),
        line.replace("-5.0%", "-0%"),
        line.replace("-5.0%", "-100%"),
    ):
        try:
            losses(wrong)
        except DidNotRun:
            continue
        raise AssertionError(f"taken for a declared loss: {wrong!r}")
    if sys.platform != "linux":
        # What is left starts processes held to a CPU, as `perf` does on Linux.
        print("duet: self-test passed, less the stand-in builds, which are Linux's alone")
        return 0
    # The whole of it over stand-in builds: a row a run, at a rate of theirs.
    with tempfile.TemporaryDirectory() as d:
        def stand_in(name, rate, code=0, cpu=None, more=False, workload="scan", quantity="entries_per_s", held=None):
            path = os.path.join(d, name)
            with open(path, "w") as f:
                f.write(
                    f"#!{sys.executable}\nimport json, os, sys\na = sys.argv\n"
                    "if '--print-plan' in a: print('arms lmdb,supdb\\nrungs 30000,10000'); sys.exit()\n"
                    f"if {code}: sys.exit('broke')\n"
                    "assert os.environ['BENCH_DUET'] and len(os.sched_getaffinity(0)) == 1\n"
                    f"m = [dict(arm='supdb', workload='{workload}', quantity='{quantity}', samples=[{rate}, {rate}])]\n"
                    f"if {cpu}: m += [dict(m[0], quantity='cpu_us_per_op', samples=[{cpu}, {cpu}])]\n"
                    f"if {cpu}: m += [dict(m[1], workload='load')]\n"
                    f"if {more}: m += [dict(m[0], workload='load')]\n"
                    f"held, out = {held!r}, []\n"
                    "if held in ('supdb', 'lmdb'): out = [(held, 'snapshot-hold kept_disk_bytes_per_byte at 10000, rep 1: why')]\n"
                    "elif held is not None: m += [dict(m[0], workload='snapshot-hold', "
                    "quantity='kept_disk_bytes_per_byte', samples=[held] * 2)]\n"
                    "json.dump({'measurements': m, 'left_out': out}, open(a[a.index('--out') + 1] + '/r.json', 'w'))\n"
                )
            os.chmod(path, 0o755)
            return path

        def go(base, head, *tests, seconds=None, shard=None, gap=0, sample=run, declared=(), suite=None, cpu=False):
            a = argparse.Namespace(
                base=base, head=head, tests=list(tests), seconds=seconds, shard=shard, cpu=0, gap=gap, suite=suite,
                judge_cpu=cpu,
            )
            a.declared = list(declared)
            with contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(out):
                try:
                    code = perf(a, sample, lambda _: None)
                except DidNotRun as e:
                    return 2, str(e)
            return code, out.getvalue()

        a, b, slow, broke = stand_in("a", 100), stand_in("b", 100), stand_in("slow", 90), stand_in("broke", 1, 3)
        assert every_test(a)[:2] == ["supdb:scan:10000", "supdb:lag:10000"]
        code, said = go(a, b, "supdb:scan:10000")
        assert code == 0 and "1 of 1 tests" in said, said
        code, said = go(a, b, "supdb:scan:10000", "scan")
        assert code == 2 and "scan is no ARM:PASS:SIZE" in said and "Traceback" not in said, said
        code, said = go(a, slow, "supdb:scan:10000", "supdb:lag:10000")
        assert code == 1 and "SLOWER supdb:lag:10000 scan entries_per_s -10.0%" in said, said
        # Every run of it is said, in both of its sittings.
        lines = re.findall(r"^ +scan entries_per_s by run:((?: -10\.0%)+)$", said, re.M)
        assert [len(line.split()) for line in lines] == [18, 12, 18, 12], said
        # Both sides are started by paths of one length, whatever the lengths of
        # their own, and are told the run's number.
        by_path = [stand_in(name, "1e4 / len(a[0])") for name in ("p", "p" * 80)]
        assert run(by_path, "supdb:scan:10000", 0, 0) == {"scan entries_per_s": [0.0, 0.0]}
        numbered = stand_in("numbered", "100 + int(os.environ['BENCH_DUET_RUN'])")
        assert run([numbered] * 2, "supdb:scan:10000", 0, 7) == {"scan entries_per_s": [0.0, 0.0]}
        assert math.isclose(run([a, numbered], "supdb:scan:10000", 0, 7)["scan entries_per_s"][0], math.log(1.07))
        # The same rate on more CPU is slower, and on less is not.
        lean, busy = stand_in("lean", 100, cpu=10.0), stand_in("busy", 100, cpu=11.0)
        code, said = go(lean, busy, "supdb:scan:10000", cpu=True)
        assert code == 1 and "SLOWER supdb:scan:10000 scan cpu_us_per_op -9.1%" in said, said
        assert "load cpu_us_per_op" not in said, said
        assert "no cpu_us_per_op" not in said, said
        assert go(busy, lean, "supdb:scan:10000", cpu=True)[0] == 0
        # Unasked, it is printed and is no verdict, nor one left unsettled.
        code, said = go(lean, busy, "supdb:scan:10000")
        assert code == 0 and "scan cpu_us_per_op -9.1%" in said and "SLOWER" not in said, said
        apart = random.Random(7)
        noisy = lambda *_: {"scan entries_per_s": [0.0], "scan cpu_us_per_op": [apart.gauss(0.0, 0.5)]}
        code, said = go(a, b, "supdb:scan:10000", sample=noisy)
        assert code == 0 and "  8 runs" in said and "not settled" not in said, said
        assert "not settled" in go(a, b, "supdb:scan:10000", sample=noisy, cpu=True)[1]
        # A load's is judged unasked, and with it a load that is no slower by
        # its rate; the declared part of a rise is let pass, and no more.
        for w in ("load", "load-shuffled", "load-put"):
            made = dict(workload=w, quantity="ops_per_s")
            less, more = stand_in("less", 100, cpu=10.0, **made), stand_in("more_cpu", 100, cpu=10.4, **made)
            test = "supdb:load-put:10000" if w == "load-put" else "supdb:load:10000"
            code, said = go(less, more, test)
            assert code == 1 and f"SLOWER {test} {w} cpu_us_per_op -3.8%" in said, said
            assert go(more, less, test)[0] == 0
            line = f"{test}\t{w} cpu_us_per_op\t-{{}}%\ta helper's CPU for the load's time"
            assert go(less, more, test, declared=losses(line.format("3.8")))[0] == 0
            assert go(less, more, test, declared=losses(line.format("1")))[0] == 1
        noisy_load = lambda *_: {"load ops_per_s": [0.0], "load cpu_us_per_op": [apart.gauss(0.0, 0.5)]}
        assert "not settled" in go(a, b, "supdb:load:10000", sample=noisy_load)[1]
        assert not any(LOADS_CPU.search(q) for q in ("scan cpu_us_per_op", "load cpu_us_per_op_1t", "mixA cpu_us_per_op"))
        # And where a side does not record it, that is said once, and the
        # rate is judged still.
        two = ("supdb:scan:10000", "supdb:lag:10000")
        for base, head, end in ((lean, a, 0), (a, busy, 0), (a, b, 0), (lean, slow, 1)):
            code, said = go(base, head, *two)
            assert code == end and "scan cpu" not in said, said
            assert said.count("no cpu_us_per_op beside the rates of 2 tests, supdb:scan:10000 the first") == 1, said
        # A workload whose CPU is judged of no side is nothing the suite lacks.
        mixed = lambda *_: {"beside-rewrite updates_per_s": [rng.gauss(0.0, 0.01)]}
        assert "no cpu_us_per_op" not in go(a, b, "supdb:beside:10000", sample=mixed)[1]
        # A rate one side alone measured is a run that did not compare them.
        code, said = go(a, stand_in("more", 100, more=True), "supdb:scan:10000")
        assert code == 2 and "the two builds measured" in said, said
        # A cell that one side says it has no value for is not measured in that
        # run, and the rest is; one it lacks and does not say so is an error.
        kept_one, left = stand_in("kept", 100, held=1.0), stand_in("left", 100, held="supdb")
        for side, bins in enumerate(((left, kept_one), (kept_one, left))):
            got = run(bins, "supdb:lag:10000", 0, 0)
            assert got == {"scan entries_per_s": [0.0, 0.0], kept: []}, got
            assert (got[kept].side, got[kept].why) == (side, "why"), vars(got[kept])
        assert run((left, left), "supdb:lag:10000", 0, 0) == {"scan entries_per_s": [0.0, 0.0]}
        for silent in (a, stand_in("others", 100, held="lmdb")):
            code, said = go(silent, kept_one, "supdb:lag:10000")
            assert code == 2 and "the two builds measured" in said, said

        # Lacking now on one side and now on the other it is judged by the runs
        # that have it, and is no verdict where those are half or fewer.
        def lacking(some, side, shift=0.0):
            has = lambda i: {kept: LeftOut(side(i), f"of {side(i)}") if i % 40 in some else [shift]}
            return lambda bins, test, cpu, i: {"scan entries_per_s": [0.0]} | has(i)

        turns = lambda i: i // 2 % 2
        code, said = go(a, b, "supdb:lag:10000", sample=lacking(range(0, 40, 3), turns))
        assert code == 0 and "1 settled, 0 ended unsettled" in said, said
        assert go(a, b, "supdb:lag:10000", sample=lacking(range(0, 40, 3), turns, -0.1))[0] == 1
        code, said = go(a, b, "supdb:lag:10000", sample=lacking(range(40), turns), declared=losses(f"supdb:lag:*\t{kept}\t-5.0%\twhy"))
        assert code == 0 and "0 settled, 1 ended unsettled" in said and f"{kept} not measured" in said, said
        assert "on one side alone: the base's in 20 runs, the head's in 20" in said and "nan" not in said, said
        assert f"{kept}: the base in 20 runs, of 0\n" in said and f"{kept}: the head in 20 runs, of 1\n" in said, said
        # Where it is one build that lacks it every time, the two are not compared.
        for side, name in enumerate(("base", "head")):
            code, said = go(a, b, "supdb:lag:10000", sample=lacking(range(40), lambda i: side))
            assert code == 2 and f"perf: the {name} alone has no value, run after run: supdb:lag:10000 {kept}" in said, said
        # Twice the bytes is a loss, by the runs that have them where every
        # other lacks them too, on either side by turns.
        for sample, bins in (
            (run, [stand_in(f"held{v}", 100, held=v) for v in (1.0, 2.0)]),
            (lambda *of: {"scan entries_per_s": [0.0], kept: LeftOut(of[3] // 2 % 2, "why") if of[3] % 2 else [-0.5]}, (a, b)),
        ):
            code, said = go(*bins, "supdb:lag:10000", sample=sample)
            assert code == 1 and f"SLOWER supdb:lag:10000 {kept}" in said, said
        # Twice the time is a loss, where twice a rate is a gain.
        said = {}
        for q in ("open_ms", "entries_per_s"):
            timed = [stand_in(f"{q}{v}", v, quantity=q, workload="recover") for v in (100, 200)]
            said[q] = go(*timed, "supdb:recover:10000")
        assert said["open_ms"][0] == 1 and "recover open_ms -50.0%" in said["open_ms"][1], said
        assert said["entries_per_s"][0] == 0, said
        code, said = go(a, broke, "supdb:scan:10000")
        assert code == 2 and "head ended" in said, said
        # A stretch that favours one side fails nothing, whatever it reads
        # inside it; a slower build fails in both sittings, the second held
        # past the clock where none has failed yet.
        ran = []

        def stretch(bins, test, cpu, i):
            ran.append(i)
            return {"scan entries_per_s": [rng.gauss(-0.033 if len(ran) <= 18 else 0.0, 0.01)]}

        code, said = go(a, b, "supdb:scan:10000", sample=stretch)
        assert code == 0 and "slower in one sitting and not in the next: supdb:scan:10000" in said, said
        # A rate slower ends no sitting: another that loses, not settled by
        # then, has its verdict and its second sitting, where the first was luck.
        ran.clear()

        def beside_luck(bins, test, cpu, i):
            ran.append(i)
            wide = 0.11 if len(ran) <= 18 else 0.02
            return {
                "scan entries_per_s": [-0.05 + len(ran) % 2 / 100 if len(ran) <= 27 else 0.0],
                "scan ops_per_s": [-0.1 + wide * (-1) ** len(ran)],
            }

        code, said = go(a, b, "supdb:scan:10000", sample=beside_luck)
        assert code == 1 and "SLOWER supdb:scan:10000 scan ops_per_s" in said, said
        assert "SLOWER supdb:scan:10000 scan entries_per_s" not in said, said
        # With one slower it has a verdict, and is not passed over for a test
        # that fits; nor does the clock take the verdict from it.
        settling = lambda i: {"a ops_per_s": [-0.1 + i % 2 / 100], "b ops_per_s": [0.5 * (-1) ** i]}
        for over, hopeless in ((lambda: False, lambda made: made >= 18), (lambda: False, lambda made: False)):
            said, stopped = settle(settling, over, hopeless=hopeless)
            assert said["a ops_per_s"][0] == "slower" and said["b ops_per_s"][0] is None and stopped is False, said
        assert settle(lambda i: {"b ops_per_s": [0.5 * (-1) ** i]}, lambda: False, hopeless=lambda made: True)[1] is None
        # What the second sitting does not measure is not green.
        for second in ((0, 1), ()):
            ran.clear()

            def seen(bins, test, cpu, i):
                ran.append(i)
                has = len(ran) <= 8 or len(ran) - 9 in second
                return {"scan entries_per_s": [0.0]} | ({kept: [-0.1]} if has else {})

            code, said = go(a, b, "supdb:scan:10000", sample=seen)
            assert code == 2 and "DID NOT RUN supdb:scan:10000  second sitting" in said, said
            assert f"not measured in the next: supdb:scan:10000 {kept}" in said and "level" not in said, said
            assert "and not in the next" not in said, said
        five = lambda *_: {"scan entries_per_s": [rng.gauss(-0.05, 0.02)]}
        assert sum(go(a, b, "supdb:scan:10000", sample=five)[0] for _ in range(50)) == 50
        # A rate not settled is named beside one that was slower.
        both = lambda bins, test, cpu, i: dict(five(), **{"scan ops_per_s": [0.5 * (-1) ** i]})
        code, said = go(a, b, "supdb:scan:10000", sample=both)
        assert code == 1 and re.search(r"not ruled out, one of [\d.]+% is: supdb:scan:10000 scan ops_per_s", said), said
        # Declared, it passes, and a build that loses twice as much does not;
        # nor does the loss where another size is declared, or half of it is.
        ten = lambda *_: {"scan entries_per_s": [rng.gauss(-0.105, 0.02)]}
        off = lambda size, loss: losses(f"supdb:scan:{size}\tscan entries_per_s\t{loss}\twhy")
        said = [go(a, b, "supdb:scan:10000", sample=five, declared=off("*", "-5.0%")) for _ in range(50)]
        assert not any(code for code, _ in said), said
        assert "of -5.0% declared" in said[0][1] and "at the most, over 1 rates" in said[0][1], said[0]
        for sample, declared in ((ten, off("*", "-5.0%")), (five, off("30000", "-5.0%"))):
            said = [go(a, b, "supdb:scan:10000", sample=sample, declared=declared) for _ in range(50)]
            assert all(code == 1 for code, _ in said), said
        assert "\tscan entries_per_s\t-" in said[0][1] and "declared supdb:scan:30000" in said[0][1], said[0]
        # What is left to declare is what a second line adds.
        code, said = go(a, slow, "supdb:scan:10000", declared=off("*", "-5.0%"))
        assert code == 1 and "SLOWER supdb:scan:10000 scan entries_per_s -10.0% of -5.0% declared" in said, said
        assert "supdb:scan:10000\tscan entries_per_s\t-5.3%\tWHY" in said, said
        code, said = go(a, slow, "supdb:scan:10000", declared=off("*", "-5.0%") + off("*", "-5.3%"))
        # By the line, since on GitHub each is said again as an annotation.
        lines = re.findall(r"^perf: declared .* why: -10\.0% at the most, over 1 rates$", said, re.M)
        assert code == 0 and len(lines) == 2, said
        code, said = go(a, b, declared=off("77", "-5.0%"))
        assert code == 2 and "names no test" in said, said
        clock = [0.0]

        def slow_and_long(*_):
            clock[0] += 1
            return {"scan entries_per_s": [-0.05]}

        with unittest.mock.patch.object(time, "time", lambda: clock[0]):
            code, said = go(a, b, "supdb:scan:10000", "supdb:lag:10000", seconds=41, gap=1000, sample=slow_and_long)
        assert code == 1 and "SLOWER      supdb:scan:10000  second sitting" in said, said
        assert "in its one sitting, the clock spent: supdb:lag:10000" in said, said
        # Between them the shards are every test, and each test once.
        three = ["supdb:scan:10000", "supdb:lag:10000", "supdb:read:10000"]
        halves = [go(a, b, *three, shard=f"{i}/2")[1] for i in (1, 2)]
        assert [sum(t in h for h in halves) for t in three] == [1, 1, 1], halves
        assert go(a, b, *three, shard="3/2")[0] == 2
        # The base's suite over both engines: the passes and the arms both
        # have, each side's own named and not run; a pass the head added is no
        # failure, asked for by name or not, nor is a loss declared of it.
        with open(beside("../src/engines.rs")) as f:
            arms = roster(f.read())

        def suite_of(passes):
            return types.SimpleNamespace(PASSES=passes, ARMS=arms)

        level = lambda *_: {"scan entries_per_s": [0.0]}
        # No order asked of GitHub.
        with unittest.mock.patch.object(sys.modules[__name__], "failed_lately", list):
            less = suite_of([p for p in PASSES if p != "load-put"])
            put = losses("supdb:load-put:*\tload-put ops_per_s\t-5.0%\twhy")
            code, said = go(a, b, suite=less, sample=level, declared=put)
            assert code == 0 and "supdb:scan:10000" in said and "supdb:load-put:" not in said.split("declared")[0], said
            assert re.search(r"^perf: no base to compare with: load-put$", said, re.M), said
            assert f"{2 * len(less.PASSES)} of {2 * len(less.PASSES)} tests" in said, said
            code, said = go(a, b, "supdb:load-put:10000", "supdb:scan:10000", suite=less, sample=level)
            assert code == 0 and "1 of 1 tests" in said, said
            code, said = go(a, b, "supdb:load-put:10000", suite=less, sample=level)
            assert code == 2 and "no test is in both suites" in said, said
            code, said = go(a, b, suite=suite_of(["scan", "gone"]), sample=level)
            assert code == 0 and "in the base's suite alone, and not run: gone" in said and ":gone:" not in said, said
            assert go(a, b, suite=suite_of(["gone"]), sample=level)[0] == 2
        # What the clock left no turn is counted, and one of it that failed
        # lately is named; one that had its verdict is not.
        def level_and_long(*_):
            clock[0] += 1
            return level()

        late = [f"supdb:{p}:10000" for p in ("lag", "read", "scan")]
        every = len(every_test(b))
        with unittest.mock.patch.object(sys.modules[__name__], "failed_lately", lambda: [*late, "gone:scan:1"]):
            for seconds, had in ((1, 1), (long := settled_in(level), 1), (long + 1, 1), (2 * long, 2)):
                with unittest.mock.patch.object(time, "time", lambda: clock[0]):
                    code, said = go(a, b, seconds=seconds, sample=level_and_long)
                named = re.findall(r"^perf: NO VERDICT, and it failed a run lately: (\S+)$", said, re.M)
                assert code == 0 and named == late[had:], (seconds, said)
                cut = seconds == long + 1
                assert ("the clock cut" in said) == cut, (seconds, said)
                assert f"ended before {every - had - cut} tests began" in said, (seconds, said)
            assert "NO VERDICT" not in go(a, b, sample=level)[1]
        # A test too long for the clock is passed over for one that fits: after
        # a run of it, or before any where its arm's pass was timed at a
        # smaller size, and is named.
        def lasting(seconds):
            def sample(bins, test, cpu, i):
                began.append(test)
                clock[0] += seconds(*test.split(":"))
                return level()

            return sample

        def timed(tests, seconds, lasts):
            """`tests` in `seconds`, behind a first one, which no clock cuts."""
            began.clear()
            tests = tests and [ahead, *tests]
            seconds = seconds and seconds + first * lasts(*ahead.split(":"))
            with unittest.mock.patch.object(time, "time", lambda: clock[0]):
                code, said = go(a, b, *tests, seconds=seconds, sample=lasting(lasts))
            if tests:
                assert began[:first] == [ahead] * first, began
                del began[:first]
            over = re.findall(r"^perf: too long for what was left of the clock, and have no verdict: (.*)$", said, re.M)
            return code, said, " ".join(over).split(), dict(collections.Counter(began))

        began = []
        first = min(LOOKS)
        ahead = "supdb:read:10000"
        longest, wide, short = "supdb:lag:100000", "supdb:lag:300000", "supdb:scan:10000"
        lasts = lambda arm, name, size: 50 if name == "lag" else 1
        code, said, over, ran = timed([longest], 300, lasts)
        assert code == 0 and f"the clock cut {longest}" in said and not over and ran == {longest: 6}, (said, ran)
        code, said, over, ran = timed([longest, wide, short], 300, lasts)
        assert code == 0 and over == [longest, wide] and ran == {longest: 1, short: first}, (said, ran)
        assert "2 tests began" not in said and "the clock cut" not in said and "2 of 4 tests" in said, said
        # One whose last run begins with a second left is run in its turn, and
        # one whose last run would begin as the clock ends is not.
        for seconds, had in ((50 * (first - 1) + 1, longest), (50 * (first - 1), short)):
            code, said, over, ran = timed([longest, short], seconds, lasts)
            assert code == 0 and ran[had] == first and (longest in over) == (had == short), (said, ran)
        # Where nothing that waits may fit, the one begun is run on.
        code, said, over, ran = timed([longest, wide], 300, lasts)
        assert code == 0 and not over and ran == {longest: 6}, (said, ran)
        # One a look left unsettled is passed over where its next cannot come:
        # after 27 runs of 8 s, 13 more do not fit in the 84 s left. Where it
        # can, it is made, and where nothing else waits the clock cuts it.
        def unsettled(seconds, *tests):
            began.clear()

            def sample(bins, test, cpu, i):
                began.append(test)
                clock[0] += 8 if ":ycsb:" in test else 1 if test == short else 0
                # Level at the median of each look, and too wide to settle.
                return {"scan ops_per_s": [0.5 * (-1) ** i]} if ":ycsb:" in test else level()

            with unittest.mock.patch.object(time, "time", lambda: clock[0]):
                code, said = go(a, b, *tests, seconds=seconds, sample=sample)
            return code, said, dict(collections.Counter(began))

        wide_one = "supdb:ycsb:300000"
        code, said, ran = unsettled(300, ahead, wide_one, short)
        assert code == 0 and ran == {ahead: first, wide_one: 27, short: first}, (said, ran)
        assert f"have no verdict: {wide_one}" in said and "of 3 tests 2 settled, 0 ended unsettled, 1 cut by the clock" in said, said
        code, said, ran = unsettled(39 * 8 + 1, ahead, wide_one, short)
        assert ran[wide_one] == max(LOOKS) and "not ruled out" in said, (said, ran)
        code, said, ran = unsettled(300, ahead, wide_one)
        assert code == 0 and f"the clock cut {wide_one}" in said and ran[wide_one] == 38, (said, ran)
        # The first test comes to its end whatever the clock says, its verdict
        # or its last run, though another that fits waits: a green run measured
        # something, on a machine of any speed.
        code, said, ran = unsettled(0, wide_one, short)
        assert code == 0 and ran == {wide_one: max(LOOKS)} and "not ruled out" in said, (said, ran)
        assert said.rstrip().endswith("\nperf: green: of 2 tests 0 settled, 1 ended unsettled, 1 cut by the clock"), said
        code, said, ran = unsettled(39 * 8 - 1, wide_one, short)
        assert code == 0 and ran == {wide_one: max(LOOKS)}, (said, ran)
        code, said, ran = unsettled(0, short, wide_one)
        assert code == 0 and ran == {short: first} and "of 2 tests 1 settled, 0 ended unsettled, 1 cut by the clock" in said, (said, ran)
        assert go(a, slow, short, seconds=0)[0] == 1
        # Red are the runs of which no test did: none to run, or none that starts.
        code, said = go(a, b, short, shard="2/2", sample=level)
        assert code == 2 and "judged nothing" in said, said
        assert go(a, broke, short, longest, seconds=0)[0] == 2
        # Nor is the last test turned away by a smaller size's length: it may be
        # quicker, and nothing else waits for the clock.
        lasts = lambda arm, name, size: 50 if size == "100000" else 1
        code, said, over, ran = timed([longest, short, wide], 300, lasts)
        assert code == 0 and over == [longest] and ran[wide] == first, (said, ran)
        # A green run's last line is how many tests had a verdict, of all: one
        # passed over had none, nor one a rate of which did not settle.
        assert said.rstrip().endswith("\nperf: green: of 4 tests 3 settled, 0 ended unsettled, 1 cut by the clock"), said
        wild = lambda *_: {"scan ops_per_s": [rng.gauss(0.0, 0.5)]}
        by_name = lambda bins, test, cpu, i: wild() if ":scan:" in test else level()
        code, said = go(a, b, short, longest, sample=by_name)
        assert code == 0 and re.search(r"not ruled out, one of [\d.]+% is: supdb:scan:10000 ", said), said
        assert said.rstrip().endswith("\nperf: green: of 2 tests 1 settled, 1 ended unsettled, 0 cut by the clock"), said
        # One that ends unsettled says which loss its runs do rule out: 40 runs
        # of half a log either way, which lean by none, rule out 2.43 of their
        # error, 0.5 * sqrt(40 / 39) / sqrt(40); and of a build a tenth slower
        # than its base, too wide to say so, never the tenth it lost.
        def claims(sample, declared=()):
            code, said = go(a, b, short, sample=sample, declared=declared)
            return code, said, [float(x) for x in re.findall(r"not ruled out, one of ([\d.]+)% is: ", said)]

        code, said, got = claims(lambda bins, test, cpu, i: {"scan ops_per_s": [0.5 * (-1) ** i]})
        assert code == 0 and got == [17.7], said
        assert f"not settled after {max(LOOKS)} runs, a loss of 3% not ruled out" in said, said
        lost = lambda bins, test, cpu, i: {"scan ops_per_s": [math.log(0.9) + 0.5 * (-1) ** i]}
        code, said, got = claims(lost)
        assert code == 0 and got == [26.0], said
        code, said, got = claims(lost, losses("supdb:scan:*\tscan ops_per_s\t-5.0%\twhy"))
        assert code == 0 and "a loss of 3% past the declared not ruled out" in said and got == [22.1], said
        # One test is one, however many of its rates are open.
        code, said, got = claims(lambda bins, test, cpu, i: {f"scan {q}_per_s": [0.5 * (-1) ** i] for q in ("ops", "reads")})
        assert got == [17.7] * 2 and "of 1 tests 0 settled, 1 ended unsettled, 0 cut" in said, said
        # A count that grew in most runs, by no more signs than luck has.
        grew = lambda bins, test, cpu, i: {"load bytes_on_disk_per_byte": [-0.05 if i % 5 < 3 else 0.05]}
        code, said, got = claims(grew)
        assert code == 0 and "a loss of 3% not ruled out, nor any other: " in said and not got, said
        # Runs of two shapes that settle nothing are counted by shape, in the
        # rate's own percent and not in what is past the declared.
        two = lambda bins, test, cpu, i: {"scan ops_per_s": [math.log(0.7 if i % 2 else 1.1)]}
        code, said, got = claims(two, losses("supdb:scan:*\tscan ops_per_s\t-5.0%\twhy"))
        assert code == 0 and "scan ops_per_s is of 2 shapes: 20 runs about -30.0%, 20 runs about +10.0%\n" in said, said
        assert "shapes" not in claims(wild)[1]
        # A smaller size of a pass says nothing against a larger's being short,
        # and a larger size's length nothing of a smaller one's.
        small = "supdb:lag:10000"
        lasts = lambda arm, name, size: 50 if size == "100000" else 1
        code, said, over, ran = timed([longest, small], 300, lasts)
        assert code == 0 and over == [longest] and ran[small] == first, (said, ran)
        # One slow run turns no test away, the one it is of or the next.
        slow_once = lambda arm, name, size: 100 if began[first:] == [short, short] else 1
        code, said, over, ran = timed([short, "supdb-old:scan:10000"], 116, slow_once)
        assert code == 0 and not over and "3 of 3 tests" in said, (said, ran)
        # Nor does one arm's length say anything of another's.
        other = "supdb-old:lag:100000"
        code, said, over, ran = timed([longest, other], 300, lambda arm, *_: 50 if arm == "supdb" else 1)
        assert code == 0 and over == [longest] and ran[other] == first, (said, ran)
        # One passed over that failed a run lately is named as that too.
        with unittest.mock.patch.object(sys.modules[__name__], "failed_lately", lambda: [short, "supdb:lag:30000"]):
            code, said, over, ran = timed([], 300, lambda arm, name, size: 50 if name == "lag" else 1)
        assert code == 0 and "supdb:lag:30000" in over and "it failed a run lately: supdb:lag:30000" in said, said
        # With no clock nothing is passed over, however long.
        code, said, over, ran = timed([longest, short], None, lambda *_: 1e9)
        assert code == 0 and not over and "3 of 3 tests" in said, said
        plan = [f"{x}:scan:10000" for x in ("supdb", "supdb-old")]
        sides = (["scan"], ["supdb", "supdb-new", "supdb-unbuilt"]), (["scan"], ["supdb", "supdb-old", "supdb-unbuilt"])
        with contextlib.redirect_stdout(io.StringIO()) as out:
            assert shared(plan, [], *sides) == (["supdb:scan:10000"], ["supdb-new:scan:10000"])
        assert "alone, and not run: supdb-old\n" in out.getvalue(), out.getvalue()
        assert "compare with: supdb-new\n" in out.getvalue(), out.getvalue()
        # A build of many orders: each run takes the next, and one slow
        # order among them is not a slower build.
        orders = os.path.join(d, "orders")
        os.mkdir(orders)
        for i in range(40):
            os.link(slow if i == 3 else b, os.path.join(orders, str(i)))
        assert build(orders, 41) == os.path.join(orders, "1") and build(a, 41) == a
        assert go(a, orders, "supdb:scan:10000")[0] == 0
    print("duet: self-test passed")
    return 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    ap = argparse.ArgumentParser(usage=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("base")
    r.add_argument("head")
    r.add_argument("tests", nargs="*")
    r.add_argument("--seconds", type=float)
    r.add_argument("--shard")
    r.add_argument("--gap", type=float, default=GAP)
    r.add_argument("--spent")
    r.add_argument("--suite")
    r.add_argument("--judge-cpu", action="store_true")
    r.add_argument("--cpu", type=int, default=(os.cpu_count() or 1) - 1)
    sub.add_parser("chances")
    c = sub.add_parser("collect")
    c.add_argument("base")
    c.add_argument("head")
    c.add_argument("out")
    c.add_argument("tests", nargs="+")
    c.add_argument("--runs", type=int, required=True)
    c.add_argument("--start", type=int, default=0)
    c.add_argument("--cpu", type=int, default=(os.cpu_count() or 1) - 1)
    a = ap.parse_args()
    if a.cmd == "chances":
        return chances()
    try:
        if a.cmd == "collect":
            return collect(a)
        a.suite = suite_at(a.suite) if a.suite else None
        a.declared = []
        if a.spent:
            passes = [*PASSES, *(a.suite.PASSES if a.suite else ())]
            with open(beside("slower.txt")) as ours, open(a.spent) as base:
                a.declared = losses(ours.read(), base.read(), passes)
        with speaking(a.suite) if a.suite else contextlib.nullcontext():
            return perf(a)
    except DidNotRun as e:
        print(f"duet: did not run: {e}", file=sys.stderr)
        return 2
    except Exception:
        # Python's own exit for it is 1, which says slower.
        traceback.print_exc()
        return 2


if __name__ == "__main__":
    sys.exit(main())
