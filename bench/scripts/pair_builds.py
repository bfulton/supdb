#!/usr/bin/env python3
"""Two builds of `bench` priced against each other over the same arms, where
one process cannot hold both (two versions of LMDB define the same symbols):

    python3 scripts/pair_builds.py BIN_A BIN_B SIZE [bench run options...]

`bench run --scale quick --reps 1` at SIZE from each build in turn, A first
in one round and B in the next, `ROUNDS` of them in the environment (six
where unset), the options after SIZE its own (`--passes`, `--arms`). Each
quantity of each arm is printed as B's median over A's and the rounds of
each side, a rate's above one and a cost's below one being B the better.
Every SUPDB_ variable and glibc's tunables are unset, as `pair.sh` has them.
Exits with the first run that fails.
"""
import glob
import json
import os
import statistics
import subprocess
import sys
import tempfile


def row(binary, size, options, env):
    with tempfile.TemporaryDirectory() as out:
        cmd = [binary, "run", "--scale", "quick", "--top", size, "--bottom", size]
        cmd += ["--reps", "1", "--out", out, *options]
        ran = subprocess.run(cmd, env=env, capture_output=True, text=True)
        if ran.returncode != 0:
            sys.exit(f"pair_builds: {binary} exited {ran.returncode}\n{ran.stderr[-2000:]}")
        rows = glob.glob(f"{out}/**/quick/*.json", recursive=True)
        if len(rows) != 1:
            sys.exit(f"pair_builds: {binary} left {len(rows)} rows")
        measured = json.load(open(rows[0]))["measurements"]
    return {
        (m["arm"], m["workload"], m["quantity"]): statistics.median(m["samples"])
        for m in measured
        if "size" in m and m["samples"]
    }


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    a, b, size, options = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    if os.path.samefile(a, b):
        sys.exit("pair_builds: the two builds are one file")
    scrub = ("GLIBC_TUNABLES", "MALLOC_ARENA_MAX")
    env = {k: v for k, v in os.environ.items() if not k.startswith("SUPDB_") and k not in scrub}
    rounds = int(os.environ.get("ROUNDS", "6"))
    got = {a: [], b: []}
    for r in range(rounds):
        for which in (a, b) if r % 2 == 0 else (b, a):
            got[which].append(row(which, size, options, env))
        print(f"pair_builds: round {r + 1} of {rounds}", file=sys.stderr)
    for key in sorted(set.intersection(*(set(x) for x in got[a] + got[b]))):
        xs, ys = [x[key] for x in got[a]], [y[key] for y in got[b]]
        base = statistics.median(xs)
        if base == 0:
            continue
        above = sum(y > x for x, y in zip(xs, ys))
        each = " ".join(f"{y / x:.3f}" if x else "-" for x, y in zip(xs, ys))
        print(f"{' '.join(key):60} {statistics.median(ys) / base:.3f}  {above} of {rounds}  {each}")


if __name__ == "__main__":
    main()
