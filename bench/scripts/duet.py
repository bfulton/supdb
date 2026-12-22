#!/usr/bin/env python3
"""duet.py: two builds of the suite run as a duet, on one CPU at one moment.

    duet.py collect BASE HEAD OUT --runs N [--cpu C] TEST...

A test is ARM:PASS:SIZE. A run is one process of each build, both held to one
CPU, meeting where each pass starts and ending it together (`src/duet.rs`):
the kernel alternates them every few milliseconds, so what a neighbour of the
host takes from one it takes from the other. A rep of the two is a pair, and
its ratio is head's rate over base's. `collect` writes every pair, a line of
JSON a run: the test, the run, and by quantity the logs of the ratios.
"""
import argparse
import glob
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile
import time

REPS = 2
PASS_MS = 400


class DidNotRun(Exception):
    """A side that failed: no verdict, exit 2."""


def quantity(m):
    return m["workload"] + " " + m["quantity"]


def higher_is_better(m):
    return m["quantity"].startswith(("entries_per_s", "reads_per_s", "ops_per_s", "updates_per_s"))


def run(bins, test, cpu, first, reps=REPS, pass_ms=PASS_MS):
    """One process of each of `bins` (base, head): {quantity: [log ratio]}."""
    arm, passes, size = test.split(":")
    root = tempfile.mkdtemp(prefix="supdb-duet-")
    try:
        page = os.path.join(root, "page")
        with open(page, "wb") as f:
            f.write(bytes(4096))
        env = {k: v for k, v in os.environ.items() if not k.startswith(("SUPDB_", "BENCH_DUET"))}
        procs = [None, None]
        for side in (first, 1 - first):
            d = os.path.join(root, str(side))
            os.makedirs(os.path.join(d, "tmp"))
            args = [bins[side], "run", "--scale", "quick", "--reps", str(reps)]
            args += ["--min-pass-ms", str(pass_ms), "--arms", arm, "--top", size]
            args += ["--bottom", size, "--passes", passes, "--out", d]
            with open(os.path.join(d, "err"), "wb") as err:
                procs[side] = subprocess.Popen(
                    ["taskset", "-c", str(cpu)] + args,
                    env=dict(env, TMPDIR=os.path.join(d, "tmp"), BENCH_DUET=f"{page}:{side}"),
                    stdout=subprocess.DEVNULL,
                    stderr=err,
                )
        ends = [p.wait() for p in procs]
        got = []
        for side, end in enumerate(ends):
            d = os.path.join(root, str(side))
            if end:
                with open(os.path.join(d, "err"), errors="replace") as f:
                    raise DidNotRun(f"{test}: {('base', 'head')[side]} ended {end}: {f.read()[-1500:]}")
            rows = glob.glob(os.path.join(d, "**", "*.json"), recursive=True)
            ms = [m for r in rows for m in json.load(open(r))["measurements"]]
            got.append({quantity(m): m["samples"] for m in ms if m["arm"] == arm and higher_is_better(m)})
        both = got[0].keys() & got[1].keys()
        out = {}
        for q in sorted(both):
            b, h = got[0][q], got[1][q]
            if len(b) != len(h) or not b:
                raise DidNotRun(f"{test}: {q}: {len(b)} reps against {len(h)}")
            if min(b) > 0 and min(h) > 0:
                out[q] = [math.log(y / x) for x, y in zip(b, h)]
        return out
    finally:
        shutil.rmtree(root, ignore_errors=True)


def collect(a):
    bins = [os.path.abspath(a.base), os.path.abspath(a.head)]
    with open(a.out, "a") as out:
        for i in range(a.start, a.start + a.runs):
            for test in a.tests:
                began = time.time()
                got = run(bins, test, a.cpu, i % 2)
                line = {"test": test, "run": i, "secs": round(time.time() - began, 2), "pairs": got}
                out.write(json.dumps(line) + "\n")
                out.flush()
    return 0


def main():
    ap = argparse.ArgumentParser(usage=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("collect")
    c.add_argument("base")
    c.add_argument("head")
    c.add_argument("out")
    c.add_argument("tests", nargs="+")
    c.add_argument("--runs", type=int, required=True)
    c.add_argument("--start", type=int, default=0)
    c.add_argument("--cpu", type=int, default=(os.cpu_count() or 1) - 1)
    a = ap.parse_args()
    try:
        return collect(a)
    except DidNotRun as e:
        print(f"duet: did not run: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
