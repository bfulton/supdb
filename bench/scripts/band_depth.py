#!/usr/bin/env python3
"""How a band reads at a depth: the gate replayed over the banked rows.

Each row of a scale is gated against only its N most recent predecessors of
its class, for each N asked, and the rows counted are those with as many
predecessors as the deepest N, so every depth reads the same rows. Three
counts a depth, each a count of rows:

  comparators  a comparator below its rows: code no engine change touches,
               so the band read one engine as outside itself
  host         a floor out of band
  arms         an arm's cell worse than each of its rows and withheld by
               neither control: a regression at the window, a thin band
               short of it

    python3 scripts/band_depth.py [--runs runs] [--scale quick]
        [--depths 3,5,10] [--bench BIN]

The defaults are the suite's own `runs/` and release binary, wherever the
script is called from, the binary under the target directory cargo names
(`scripts/target.sh`).

The class of a row is the gate's own reading of it, never recomputed here.
"""

import argparse
import collections
import os
import re
import shutil
import subprocess
import sys
import tempfile


def gate(bench, row, runs):
    p = subprocess.run(
        [bench, "gate", row, "--runs", runs], capture_output=True, text=True
    )
    if p.returncode not in (0, 1):
        sys.exit(f"band_depth: the gate did not run on {row}: {p.stderr.strip()}")
    return p.stdout + p.stderr


def read(text):
    """The three counts' answers for one gate report."""
    comparators = re.search(r"^comparators: (\d+) below", text, re.M)
    arms = re.search(r"^REGRESSED: (\d+) of", text, re.M) or re.search(
        r"^  thin band for (\d+) of", text, re.M
    )
    return {
        "comparators": bool(comparators),
        "host": "host: OUT OF BAND" in text,
        "arms": bool(arms),
    }


def self_test():
    full = (
        "gate: class a/b/4c/16g/none scale quick -- 10 prior rows (window 10)\n"
        "host: OUT OF BAND -- mem-floor ops_per_s median 1 against the window's medians [2, 3]."
        " Every quantity that moves with the machine gets no verdict.\n"
        "comparators: 2 below their window (lmdb read reads_per_s); an arm's"
        " regression in those workloads gets no verdict\n"
        "REGRESSED: 3 of 40 quantities are worse than every row in the window\n"
    )
    assert read(full) == {"comparators": True, "host": True, "arms": True}, read(full)
    clean = (
        "gate: class a/b/4c/16g/none scale quick -- 3 prior rows (window 10)\n"
        "host: floors within the window (4 of 4)\n"
        "comparators: none below their window\n"
        "ok: nothing worse than the window (0 flagged)\n"
    )
    assert read(clean) == {"comparators": False, "host": False, "arms": False}, read(
        clean
    )
    thin = clean.replace(
        "ok: ",
        "  thin band for 2 of 40 quantities: worse than every row the class has\nok: ",
    )
    assert read(thin) == {"comparators": False, "host": False, "arms": True}, read(thin)
    print("band_depth self-test: ok")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    suite = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    ap.add_argument("--runs", default=os.path.join(suite, "runs"))
    ap.add_argument("--scale", default="quick")
    ap.add_argument("--depths", default="3,5,10")
    ap.add_argument("--bench", default=None)
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    if args.bench is None:
        target = subprocess.run(
            ["sh", os.path.join(suite, "scripts", "target.sh")],
            capture_output=True,
            text=True,
        )
        if target.returncode != 0:
            sys.exit(f"band_depth: no target directory: {target.stderr.strip()}")
        args.bench = os.path.join(target.stdout.strip(), "release", "bench")
    depths = sorted(int(d) for d in args.depths.split(","))
    rows_dir = os.path.join(args.runs, args.scale)
    rows = sorted(f for f in os.listdir(rows_dir) if f.endswith(".json"))
    if not rows:
        sys.exit(f"band_depth: no row under {rows_dir}")

    scratch = tempfile.mkdtemp(prefix="supdb-band-depth-")
    try:
        empty = os.path.join(scratch, "empty")
        os.mkdir(empty)
        by_class = collections.defaultdict(list)
        for f in rows:
            text = gate(args.bench, os.path.join(rows_dir, f), empty)
            m = re.search(r"^gate: class (\S+) scale", text, re.M)
            if not m:
                sys.exit(f"band_depth: no class in the gate's report of {f}")
            # File names begin with the row's time, so each class's list
            # is in the order its rows were taken.
            by_class[m.group(1)].append(f)

        counts = {n: collections.Counter() for n in depths}
        read_rows = 0
        for cls, files in sorted(by_class.items()):
            for i in range(depths[-1], len(files)):
                read_rows += 1
                for n in depths:
                    band = os.path.join(scratch, "band")
                    os.makedirs(os.path.join(band, args.scale))
                    for f in files[i - n : i]:
                        os.symlink(
                            os.path.abspath(os.path.join(rows_dir, f)),
                            os.path.join(band, args.scale, f),
                        )
                    answers = read(
                        gate(args.bench, os.path.join(rows_dir, files[i]), band)
                    )
                    shutil.rmtree(band)
                    for k, v in answers.items():
                        counts[n][k] += int(v)
        classes = sum(1 for f in by_class.values() if len(f) > depths[-1])
        print(
            f"{read_rows} rows of {classes} classes at scale {args.scale},"
            f" each against its last N rows"
        )
        print(f"{'N':>3}  {'comparators':>11}  {'host':>4}  {'arms':>4}")
        for n in depths:
            c = counts[n]
            print(f"{n:>3}  {c['comparators']:>11}  {c['host']:>4}  {c['arms']:>4}")
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    main()
