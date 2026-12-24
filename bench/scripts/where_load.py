#!/usr/bin/env python3
"""Where a load by put that never syncs spends its time, on each side.

  where_load.py BASE_DIR HEAD_DIR ORDERS SIZE

The two directories hold a duet's builds by link order (`0`, `1`, ...). Each
order's two builds load the store by turns, each alone, and then the two at
once as a duet runs them; the load's own phases (`SUPDB_LOAD_PHASES`) are
read of each, and last each side's system calls (strace).
"""
import collections, math, os, re, shutil, statistics, subprocess, sys, tempfile, time

base, head, orders, size = sys.argv[1:5]
orders, dirs = int(orders), (base, head)
cpu = sorted(os.sched_getaffinity(0))[-1]
FIELDS = ("commits", "sync", "total", "commits cpu", "commits flt", "sync cpu", "sync flt")
LINE = re.compile(
    r"loadphases \S+ size \d+ commits \d+ ms ([\d.]+) first [\d.]+ max [\d.]+ sync ([\d.]+) total ([\d.]+)"
    r" \| commits cpu ([\d.]+) flt (\d+) \| sync cpu ([\d.]+) flt (\d+)"
)
NAMES = ("base", "head")


def start(side, root, place, i, paired, before=()):
    d = os.path.join(root, str(place))
    os.makedirs(os.path.join(d, "tmp"))
    started = os.path.join(d, "bench")
    os.symlink(os.path.join(os.path.abspath(dirs[side]), str(i % len(os.listdir(dirs[side])))), started)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("SUPDB_", "BENCH_"))}
    env |= {"TMPDIR": os.path.join(d, "tmp"), "SUPDB_LOAD_PHASES": "1", "SUPDB_LAG_MARK": "1", "BENCH_DUET_RUN": str(i)}
    if paired:
        env["BENCH_DUET"] = f"{os.path.join(root, 'page')}:{place}"
    args = [*before, "taskset", "-c", str(cpu), started, "run", "--scale", "quick", "--reps", "1"]
    args += ["--min-pass-ms", "200", "--arms", "supdb-ingest", "--top", size, "--bottom", size]
    args += ["--passes", "load-put", "--out", d]
    with open(os.path.join(d, "err"), "wb") as err:
        return d, subprocess.Popen(args, env=env, stdout=subprocess.DEVNULL, stderr=err)


def read(d, p):
    end = p.wait()
    text = open(os.path.join(d, "err"), errors="replace").read()
    if end:
        sys.exit(f"where_load: a run ended {end}\n{text[-3000:]}")
    lines = [[float(x) for x in m] for m in LINE.findall(text)]
    if not lines:
        sys.exit(f"where_load: a run printed no phases\n{text[-3000:]}")
    return [statistics.median(c) for c in zip(*lines)]


def turn(i, paired):
    got = [None, None]
    root = tempfile.mkdtemp(prefix="supdb-where-")
    try:
        with open(os.path.join(root, "page"), "wb") as f:
            f.write(bytes(4096))
        first, places = i % 2, (0, 1) if i // 2 % 2 else (1, 0)
        if paired:
            on = {s: start(s, root, places[s], i, True) for s in (first, 1 - first)}
            for s, (d, p) in on.items():
                got[s] = read(d, p)
        else:
            for s in (first, 1 - first):
                got[s] = read(*start(s, root, places[s], i, False))
    finally:
        shutil.rmtree(root, ignore_errors=True)
    return got


for paired in (False, True):
    rows = [turn(i, paired) for i in range(orders)]
    print(f"where: == {size} keys, {'both at once' if paired else 'each alone'}: milliseconds a load, medians of {orders}")
    print("where:       " + "".join(f"{f:>13}" for f in FIELDS))
    for s in (0, 1):
        print(f"where: {NAMES[s]}  " + "".join(f"{statistics.median(r[s][k] for r in rows):13.2f}" for k in range(len(FIELDS))))
    for k, f in enumerate(FIELDS[:4] + FIELDS[5:6]):
        k = FIELDS.index(f)
        lr = [math.log(r[0][k] / r[1][k]) for r in rows if r[0][k] > 0 and r[1][k] > 0]
        if len(lr) > 1:
            m, e = statistics.mean(lr), statistics.stdev(lr) / math.sqrt(len(lr))
            print(f"where: {f:>12}: head better by {100 * m:+.1f}% +- {100 * e:.1f}")

CALLS = "fdatasync,fsync,sync_file_range,pwrite64,pwritev,write,writev,ftruncate,fallocate,rename,renameat2,unlink,unlinkat,futex,madvise,mmap,munmap,clone3,openat"
# strace stamps the wall clock, the suite's marks are of the monotonic one.
ahead = time.time() - time.clock_gettime(time.CLOCK_MONOTONIC)
for s in (0, 1):
    root = tempfile.mkdtemp(prefix="supdb-where-")
    try:
        out = os.path.join(root, "calls")
        d, p = start(s, root, 0, 0, False, ("strace", "-f", "-T", "-ttt", "-y", "-e", "trace=" + CALLS, "-o", out))
        read(d, p)
        marks = re.findall(r"phasemark \S+ load (start|sync|end) ([\d.]+)", open(os.path.join(d, "err")).read())
        at = {k: [float(t) + ahead for e, t in marks if e == k] for k in ("start", "sync", "end")}
        loads = list(zip(at["start"], at["sync"], at["end"]))
        n, t, slow, main = collections.Counter(), collections.Counter(), [], None
        for l in open(out, errors="replace"):
            m = re.match(r"(\d+)\s+([\d.]+) (?:<\.\.\. )?(\w+)(.*?)<([\d.]+)>$", l.rstrip())
            main = main or l.split()[0]
            of = m and next((x for x in loads if x[0] <= float(m[2]) <= x[2]), None)
            if not of:
                continue
            what = "writer" if m[1] == main else "helper", "commits" if float(m[2]) < of[1] else "sync", m[3]
            n[what] += 1
            t[what] += float(m[5])
            if float(m[5]) > 0.0005 and m[3] != "futex":
                slow.append((float(m[5]), *what, re.sub(r"[^ ]*/", "", m[4])[-60:]))
        print(f"where: == {NAMES[s]}: system calls a load (of {len(loads)}, slowed by strace), count and milliseconds")
        for what, k in sorted(n.items(), key=lambda x: -t[x[0]])[:18]:
            print(f"where: {what[0]:7}{what[1]:8}{what[2]:16}{k / len(loads):8.1f}{1000 * t[what] / len(loads):9.3f}")
        for x in sorted(slow, reverse=True)[:12]:
            print("where:   %.2f ms %s %s %s %s" % (1000 * x[0], *x[1:]))
    finally:
        shutil.rmtree(root, ignore_errors=True)
