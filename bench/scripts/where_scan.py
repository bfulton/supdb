#!/usr/bin/env python3
"""Where a scan behind a full rewrite spends its time, on each side of a pair.

  where_scan.py PERF BASE_DIR HEAD_DIR ORDERS ARM MS

The two directories hold a duet's builds by link order (`0`, `1`, ...). Each
order's two builds run the lag pass by turns under `perf record`'s clock
samples; the samples of its last point are laid on functions, and on
instructions of the functions that hold the most, as nanoseconds a scan.
"""
import collections, json, os, re, shutil, subprocess, sys, tempfile

perf, base, head, orders, arm, ms = sys.argv[1:7]
orders, ms = int(orders), int(ms)
cpu = sorted(os.sched_getaffinity(0))[-1]
event = os.environ.get("WHERE_EVENT", "cpu-clock")
short = lambda s: re.sub(r"Cs[0-9A-Za-z]+_", "", s)


def run(binary):
    """One run: (nanoseconds a scan, samples by (function, offset))."""
    work = tempfile.mkdtemp(prefix="supdb-where-")
    data = os.path.join(work, "p.data")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("SUPDB_", "BENCH_"))}
    env |= {"TMPDIR": work, "SUPDB_LAG_MARK": "1"}
    cmd = ["taskset", "-c", str(cpu), perf, "record", "-q", "-F", "4999", "-e", event,
           "-k", "CLOCK_MONOTONIC", "-o", data, binary, "run", "--scale", "quick", "--reps", "1",
           "--min-pass-ms", str(ms), "--arms", arm, "--top", "10000", "--bottom", "10000",
           "--passes", "lag", "--out", os.path.join(work, "out")]
    got = subprocess.run(cmd, env=env, capture_output=True, text=True)
    if got.returncode:
        sys.exit("where_scan: a run failed\n" + got.stderr[-3000:])
    marks = re.findall(r"lagmark \S+ 100 (start|end) ([\d.]+)", got.stderr)
    t = [float(x) for _, x in marks]
    rate = None
    for d, _, fs in os.walk(os.path.join(work, "out")):
        for f in fs:
            if f.endswith(".json"):
                for m in json.load(open(os.path.join(d, f)))["measurements"]:
                    if (m.get("workload"), m.get("quantity")) == ("scan-lag", "entries_per_s_upd100pct"):
                        rate = float(m["samples"][0])
    count = collections.Counter()
    for a, b in zip(t[0::2], t[1::2]):
        out = subprocess.run([perf, "script", "-i", data, "--time", f"{a:.9f},{b:.9f}",
                              "-F", "ip,sym,symoff"], capture_output=True, text=True).stdout
        for l in out.split("\n"):
            m = re.match(r"\s*[0-9a-f]+\s+(.*?)\+0x([0-9a-f]+)\s*$", l)
            if m:
                count[short(m[1]), int(m[2], 16)] += 1
    walls = [b - a for a, b in zip(t[0::2], t[1::2])]
    shutil.rmtree(work)
    return rate, sum(walls), count


def listing(binary, names):
    """Each named function's instructions by offset."""
    out, on, start = {}, None, 0
    p = subprocess.Popen(["objdump", "-d", "-C", "--no-show-raw-insn", binary], stdout=subprocess.PIPE, text=True)
    for l in p.stdout:
        m = re.match(r"^([0-9a-f]+) <(.*)>:$", l)
        if m:
            on = short(m[2]) if short(m[2]) in names else None
            start = int(m[1], 16)
            continue
        m = on and re.match(r"^\s*([0-9a-f]+):\s+(.*)$", l)
        if m:
            text = re.sub(r"<.*$", "", m[2].split("#")[0])
            out[on, int(m[1], 16) - start] = " ".join(text.split())
    return out


sides = {"base": base, "head": head}
total, rates = {s: collections.Counter() for s in sides}, {s: [] for s in sides}
for i in range(orders):
    for s in ("base", "head") if i % 2 == 0 else ("head", "base"):
        rate, wall, count = run(os.path.join(sides[s], str(i)))
        ns = 1e11 / rate if rate else float("nan")
        rates[s].append(ns)
        n = sum(count.values())
        for k, v in count.items():
            total[s][k] += v / n * (ns if ns == ns else 1000.0) / orders
print("where: nanoseconds a scan of a hundred, by order")
for s in sides:
    print(f"where: {s:5}", " ".join(f"{x:.0f}" for x in rates[s]), " mean %.1f" % (sum(rates[s]) / orders))
fn = {s: collections.Counter() for s in sides}
for s in sides:
    for (f, _), v in total[s].items():
        fn[s][f] += v
print("where: nanoseconds a scan by function: base, head, head less base")
names = sorted(set(fn["base"]) | set(fn["head"]), key=lambda f: -max(fn["base"][f], fn["head"][f]))
for f in names[:26]:
    b, h = fn["base"][f], fn["head"][f]
    print(f"where: {b:8.1f} {h:8.1f} {h - b:+7.1f}  {f[-110:]}")
hot = {f for f in names[:4]}
for s in sides:
    text = listing(os.path.join(sides[s], "0"), hot)
    for f in names[:4]:
        print(f"where: {s}: {f[-90:]}")
        for (g, o), v in sorted(total[s].items(), key=lambda x: x[0][1]):
            if g == f and v >= 1.0:
                print(f"where:   {o:6x} {v:7.1f}  {text.get((g, o), '?')}")
