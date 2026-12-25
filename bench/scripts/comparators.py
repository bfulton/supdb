#!/usr/bin/env python3
"""The suite's comparator cells against the comparators' own tools.

Reads the row `bench/scripts/comparators.sh` wrote (`OUT/quick/*.json`, the
arms `rocksdb-tuned` and `lmdb`) and the tools' outputs (`OUT/tools/
rocksdb-N.txt` from db_bench and `rocksdb-N-events.txt` from its store's
`LOG`, `OUT/tools/lmdb-N.txt` from lmdb_bench), and
prints one table: at every rung of the quick ladder, the suite's load, point
read and scan cell beside the tool's, and their ratio. The rule, registered
in bench/DESIGN.md, "Arms", before the first run: the suite's cell is at
least MARGIN of the tool's on every quantity the tool measures, or this
exits 1 naming each quantity under it. A suite cell far below the tool's is
a comparator the suite has configured or driven badly, which is the finding;
one far above it is the tool driven badly, and is printed, not failed.

    python3 scripts/comparators.py OUT
    python3 scripts/comparators.py --self-test
"""
import glob
import json
import re
import statistics
import sys

MARGIN = 0.7
RUNGS = (10_000, 30_000, 100_000, 300_000)
# (suite workload, suite quantity, the row's name for the cell) and how the
# tool's figure maps to the suite's unit.
CELLS = [
    ("load", "ops_per_s", "load keys/s"),
    ("read", "reads_per_s_1t", "point reads/s"),
    ("scan", "entries_per_s", "scan entries/s"),
]


def suite_cells(out):
    rows = glob.glob(f"{out}/quick/*.json")
    if len(rows) != 1:
        sys.exit(f"comparators: expected one row under {out}/quick, found {len(rows)}")
    ms = json.load(open(rows[0]))["measurements"]
    med = {}
    for m in ms:
        if "size" not in m:
            continue
        med[(m["arm"], m["workload"], m["quantity"], m["size"])] = statistics.median(m["samples"])
    return med


def flush_secs(path):
    """The seconds the flush after db_bench's load took, from its first
    start to its last end in the store's event log."""
    at = {"flush_started": [], "flush_finished": []}
    for line in open(path):
        e = json.loads(line[line.index("{"):])
        if e.get("event") in at:
            at[e["event"]].append(e["time_micros"])
    start, end = at.values()
    if not start or len(start) != len(end):
        sys.exit(f"comparators: {path} holds {len(start)} flushes begun and {len(end)} ended: "
                 "db_bench's reads are of its memtable, and the arm's of files")
    return (max(end) - min(start)) / 1e6


def db_bench(path, n):
    """db_bench's rates: fillseq keys/s with the flush the arm's load ends in,
    readrandom reads/s, seekrandom seeks/s, each from its `N ops/sec` line."""
    got = {}
    for line in open(path):
        m = re.match(r"^(fillseq|readrandom|seekrandom)\s*:\s*[\d.]+ micros/op (\d+) ops/sec", line)
        if m:
            got[m.group(1)] = float(m.group(2))
    missing = {"fillseq", "readrandom", "seekrandom"} - set(got)
    if missing:
        sys.exit(f"comparators: {path} lacks {sorted(missing)}")
    load = n / (n / got["fillseq"] + flush_secs(path.replace(".txt", "-events.txt")))
    # A seek and 99 nexts is a scan of a hundred entries.
    return {"load": load, "read": got["readrandom"], "scan": got["seekrandom"] * 100.0}


def lmdb_bench(path, _):
    text = open(path).read()
    m = re.search(r"load_ops_per_s (\S+) read_ops_per_s (\S+) scan_entries_per_s (\S+)", text)
    if not m:
        sys.exit(f"comparators: {path} has no rates: {text.strip()[:200]}")
    return {"load": float(m.group(1)), "read": float(m.group(2)), "scan": float(m.group(3))}


def self_test():
    """The tool's load is with its flush, and a tool that never flushed, or
    was cut in one, is refused."""
    import os
    import tempfile
    event = '2026/01/01-00:00:00 1 EVENT_LOG_v1 {"time_micros": %d, "job": 2, "event": "%s"}\n'
    begun, ended = event % (5_000_000, "flush_started"), event % (5_100_000, "flush_finished")
    rates = "".join(f"{b} : 1.0 micros/op {r} ops/sec\n" for b, r in
                    (("fillseq", 1000000), ("readrandom", 900000), ("seekrandom", 80000)))
    with tempfile.TemporaryDirectory() as d:
        out = os.path.join(d, "rocksdb-100000.txt")

        def read(events):
            open(out, "w").write(rates)
            open(out.replace(".txt", "-events.txt"), "w").write(events)
            return db_bench(out, 100_000)

        # A tenth of a second of load and a tenth of flush.
        want = {"load": 500000.0, "read": 900000.0, "scan": 8000000.0}
        got = read(event % (4_000_000, "table_file_creation") + begun + ended)
        if any(abs(got[k] - want[k]) > 1 for k in want):
            sys.exit(f"comparators self-test: {got}, not {want}")
        for events in ("", begun):
            try:
                read(events)
            except SystemExit:
                continue
            sys.exit("comparators self-test: a tool that wrote no file was read")
    print("comparators self-test: ok")


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    out = sys.argv[1] if len(sys.argv) > 1 else "comparators-ci"
    med = suite_cells(out)
    lines = ["| tool | rung | quantity | suite | tool | suite/tool |", "|---|---|---|---|---|---|"]
    under = []
    for arm, tool, parse in (("rocksdb-tuned", "db_bench", db_bench), ("lmdb", "lmdb_bench", lmdb_bench)):
        for n in RUNGS:
            tool_cells = parse(f"{out}/tools/{'rocksdb' if arm == 'rocksdb-tuned' else 'lmdb'}-{n}.txt", n)
            for workload, quantity, label in CELLS:
                s = med.get((arm, workload, quantity, n))
                t = tool_cells[workload]
                if s is None:
                    sys.exit(f"comparators: the row has no {arm} {workload} {quantity} at {n}")
                ratio = s / t if t > 0 else float("inf")
                mark = "" if ratio >= MARGIN else " **under**"
                lines.append(f"| {tool} ({arm}) | {n} | {label} | {s:,.0f} | {t:,.0f} | {ratio:.2f}x{mark} |")
                if ratio < MARGIN:
                    under.append(f"{arm} {label} at {n}: {ratio:.2f}x")
    print(f"The suite's comparator cells against the tools' (the rule: at least {MARGIN:.1f}x on every quantity).\n")
    print("\n".join(lines))
    if under:
        print(f"\nUNDER the margin: {'; '.join(under)}")
        sys.exit(1)
    print(f"\nEvery cell holds the margin of {MARGIN:.1f}x.")


if __name__ == "__main__":
    main()
