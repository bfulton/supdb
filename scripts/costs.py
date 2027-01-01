#!/usr/bin/env python3
"""The figures of the design's cost section are the row's and the source's.

    python3 scripts/costs.py          docs/design.md
    python3 scripts/costs.py --red    the check shown red on known-red inputs

`docs/design.md`, *Amplification*, states two kinds of figure. The measured
table is held to the row its `<!-- rows: -->` comment names: each cell is the
median of the arm's samples at the size the text states, to two decimals.
The model's figures, the threshold's table and what the text says of a store
past a full table are worked out here again from the constants of the source.

Exit 0 green, 1 red.
"""
import json
import re
import statistics
import sys

DESIGN = "docs/design.md"
SIZE = 3_000_000
ARMS = ("supdb", "lmdb", "rocksdb-tuned")
# Each line of the measured table: its workload and its quantity.
CELLS = {
    "written to the device": ("load", "device_bytes_per_byte"),
    "the same, loaded in a random order": ("load-shuffled", "device_bytes_per_byte"),
    "kept on disk": ("load", "bytes_on_disk_per_byte"),
}
MIB, GIB = 1 << 20, 1 << 30
# The suite's shape: a 16-byte key and a 100-byte value.
SHAPE = 116


def one(path, pattern):
    """The one match of `pattern` in a source file, as whole numbers."""
    with open(path, encoding="utf-8") as f:
        found = re.findall(pattern, f.read(), re.M)
    if len(found) != 1:
        raise SystemExit(f"costs: {path}: {len(found)} matches of {pattern}")
    got = found[0] if isinstance(found[0], tuple) else (found[0],)
    return [int(x.replace("_", "")) for x in got]


class Model:
    """The seal threshold and the bytes written, by the defaults."""

    def __init__(self):
        opts = "src/db/options.rs"
        num, den = one("src/db/reader_enter.rs", r"const DATA_PER_FILE: \(u64, u64\) = \((\d+), (\d+)\);")
        self.file = den / num
        a, b = one(opts, r"^            seal_bytes: (\d+) << (\d+),")
        self.base = a << b
        self.pct = one(opts, r"^            seal_max_pct: (\d+),")[0] / 100
        self.trigger = one(opts, r"^            l0_trigger: (\d+),")[0]
        over = one("src/db/manifest.rs", r"const RECORD_OVERHEAD: usize = (\d+);")[0]
        one("src/db/manifest.rs", r"^    opts\.segment\.max_recs\(\) / (4)$")
        self.div = one("src/db/flush.rs", r"l0_trigger\.max\(1\)\.saturating_mul\((\d+)\)")[0]
        # A quarter of the index's limit, less each key's overhead.
        self.cap = GIB * SHAPE / (SHAPE + over)

    def grown(self):
        """The threshold over the store's bytes, where it grows with them."""
        return self.file / (self.div * self.trigger)

    def threshold(self, d):
        t = max(self.base, self.grown() * d)
        return min(t, self.pct * self.file * d, self.cap)

    def merged(self, d):
        return 1 + d / (self.trigger * self.threshold(d))

    def written(self, d):
        return 2 + self.merged(d)

    def says(self):
        """What the text must say, each worked out here."""
        small = self.pct * self.file
        low = self.base / small / MIB
        flat = self.base / self.grown() / MIB
        full = self.cap / self.grown() / GIB
        lo, hi = self.merged(100 * MIB), self.merged(GIB)
        return [
            f"| up to about {round(low, -1):.0f} MiB | {small * 100:.0f}% of *D*",
            f"| to about {round(flat, -1):.0f} MiB | {self.base // MIB} MiB |",
            f"| above that, to about {full:.0f} GiB | {self.grown() * 100:.2f}% of *D* |",
            f"| past it | about {self.cap / GIB:.1f} GiB |",
            f"{lo:.1f} to {hi:.1f} for D of 8 MiB to {full:.0f} GiB",
            f"{lo + 2:.1f} to {hi + 2:.1f}\n",
            f"and the model gives {self.written(SIZE * SHAPE):.1f}",
            f"Past about {full:.0f} GiB the table stands still",
            f"gives {self.written(10 * GIB):.0f} at 10 GiB, "
            f"{self.written(100 * GIB):.0f} at 100 GiB and "
            f"{round(self.written(1024 * GIB), -1):.0f} at 1 TiB",
        ]


def flat(text):
    return re.sub(r"[ \t]*\n(?!\n)", " ", text)


def check(text, model):
    """(figures held, what is wrong)."""
    bad = []
    said = model.says()
    joined = flat(text)
    for s in said:
        if s not in text and flat(s).strip() not in joined:
            bad.append(f"the source gives: {s.strip()}")
    n = len(said)
    named = re.findall(r"<!-- rows: (\S+\.json) -->", text)
    if len(named) != 1:
        return n, bad + [f"{len(named)} rows named, not one"]
    with open(named[0], encoding="utf-8") as f:
        row = json.load(f)["measurements"]
    if "an ordered load of three million keys" not in joined:
        bad.append("the measured table does not state its size")
    for label, (workload, quantity) in CELLS.items():
        want = []
        for arm in ARMS:
            got = [
                m["samples"] for m in row
                if (m["workload"], m["quantity"], m.get("size"), m["arm"]) == (workload, quantity, SIZE, arm)
            ]
            if len(got) != 1 or not got[0]:
                bad.append(f"{named[0]}: no {workload} {quantity} of {arm} at {SIZE}")
                continue
            want.append(f"{statistics.median(got[0]):.2f}")
        line = f"| {label} | " + " | ".join(want) + " |"
        n += len(want)
        if line not in text:
            bad.append(f"the row gives: {line}")
    return n, bad


def red(text, model):
    """Each kind of figure moved by hand must be refused."""
    cases = {
        "a measured cell": (r"(\| kept on disk \| )1\.", r"\g<1>9."),
        "a figure of the model": (r" at 100 GiB", " more at 100 GiB"),
        "a threshold": (r"(above that, to about )\d+", r"\g<1>99"),
        "the row's name": (r"<!-- rows: .*? -->", ""),
    }
    if check(text, model)[1]:
        print("costs red: the text is wrong before it is hurt", file=sys.stderr)
        return 1
    for name, (a, b) in cases.items():
        hurt, n = re.subn(a, b, text)
        if n != 1:
            print(f"costs red: {name} is not in the text once", file=sys.stderr)
            return 1
        if not check(hurt, model)[1]:
            print(f"costs red: {name} moved by hand passed", file=sys.stderr)
            return 1
    print(f"costs red: {len(cases)} known-red inputs refused")
    return 0


def main():
    with open(DESIGN, encoding="utf-8") as f:
        text = f.read()
    model = Model()
    if sys.argv[1:] == ["--red"]:
        return red(text, model)
    n, bad = check(text, model)
    for b in bad:
        print(f"costs: {DESIGN}: {b}")
    if bad:
        return 1
    print(f"costs: ok ({n} figures)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
