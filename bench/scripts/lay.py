"""PROBE, never to be joined: BASE_DIR HEAD_DIR RUNS PAIR...; a pair is
NAME:SIDE,SIDE:duet|solo, a side b (base) or h (head) with its PROBE_WAKE."""
import glob, json, math, os, random, re, shutil, statistics as st, subprocess, sys, tempfile, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import duet

def go(bins, wakes, mode, test, cpu, i):
    first, places = i % 2, (0, 1) if i // 2 % 2 else (1, 0)
    arm, passes, size = test.split(":")
    root = tempfile.mkdtemp(prefix="supdb-duet-")
    try:
        page = os.path.join(root, "page")
        open(page, "wb").write(bytes(4096))
        procs = [None, None]
        for side in (first, 1 - first):
            d = os.path.join(root, str(places[side]))
            os.makedirs(os.path.join(d, "tmp"))
            os.symlink(duet.build(bins[side], i), os.path.join(d, "bench"))
            env = {k: v for k, v in os.environ.items() if not k.startswith(("SUPDB_", "BENCH_"))}
            env.update(TMPDIR=os.path.join(d, "tmp"), BENCH_DUET_RUN=str(i), PROBE_WAKE=wakes[side], BENCH_LAYOUT="tasks")
            if mode == "duet":
                env["BENCH_DUET"] = f"{page}:{places[side]}"
            a = ["taskset", "-c", str(cpu), os.path.join(d, "bench"), "run", "--scale", "quick", "--reps", "1", "--min-pass-ms", "200",
                 "--arms", arm, "--top", size, "--bottom", size, "--passes", passes, "--out", d]
            procs[side] = subprocess.Popen(a, env=env, stdout=subprocess.DEVNULL, stderr=open(os.path.join(d, "err"), "wb"))
            if mode == "solo" and procs[side].wait():
                raise SystemExit("a side failed: " + open(os.path.join(d, "err")).read()[-800:])
        got = []
        for side in (0, 1):
            d = os.path.join(root, str(places[side]))
            if procs[side].wait():
                raise SystemExit("a side failed: " + open(os.path.join(d, "err")).read()[-800:])
            q = {}
            for r in glob.glob(os.path.join(d, "**", "*.json"), recursive=True):
                for m in json.load(open(r))["measurements"]:
                    if m["arm"] == arm and m["samples"]:
                        q[duet.quantity(m)] = m["samples"][-1]
            err = open(os.path.join(d, "err"), errors="replace").read()
            rates = [float(x) for x in re.findall(r"^layout rate (\S+)", err, re.M)]
            if rates: q["rate0"], q["rate1"] = rates[0], rates[-1]
            t = {}
            for w, c, run, wait, turns, u, s, f in re.findall(r"^layout (before|after) task (\S+) sched (\d+) (\d+) (\d+) utime (\S+) stime (\S+) minflt (\S+)", err, re.M):
                t.setdefault((w, c), []).append((int(run), int(wait), int(turns), int(u), int(s), int(f)))
            q["tasks"] = {c: [y - x for x, y in zip(t[("before", c)][-1], v[-1])] for (w, c), v in t.items() if w == "after" and ("before", c) in t}
            q["load"] = {c: v[-1] for (w, c), v in t.items() if w == "before"}
            got.append(q)
        return got
    finally:
        shutil.rmtree(root, ignore_errors=True)

base, head, runs, *pairs = sys.argv[1:]
runs = int(runs)
cpu = max(os.sched_getaffinity(0))
all_ = {p: [] for p in pairs}
for i in range(runs):
    for p in pairs:
        name, sides, mode, *test = p.split(":")
        a, b = sides.split(",")
        dirs = {"b": base, "h": head}
        r = go([dirs[a[0]], dirs[b[0]]], [a[1:] or "0", b[1:] or "0"], mode, ":".join(test) or "supdb-ingest:read:300000", cpu, i)
        all_[p].append(r)
for p, rs in all_.items():
    print("pair", p, "runs", len(rs))
    for q in sorted(rs[0][0]):
        if q in ("tasks", "load") or not (q.startswith("rate") or duet.judged(q)): continue
        x = [math.log(r[1][q] / r[0][q]) * (-1 if duet.lower(q) else 1) for r in rs if r[0].get(q) and r[1].get(q)]
        if len(x) < 3: continue
        m, e = st.mean(x), st.stdev(x) / len(x) ** 0.5
        print(f"  {q:34} {100*m:+6.2f} +- {100*e:4.2f}  median {100*st.median(x):+6.2f}  even {100*st.mean(x[::2]):+5.2f} odd {100*st.mean(x[1::2]):+5.2f} place0 {100*st.mean([v for k, v in enumerate(x) if k//2%2==0]):+5.2f} place1 {100*st.mean([v for k, v in enumerate(x) if k//2%2]):+5.2f}")
    for what in ("load", "tasks"):
        for side in (0, 1):
            for c in rs[0][side][what]:
                v = [r[side][what][c] for r in rs if c in r[side][what]]
                print(f"    {what} side {side} {c:16} run_us {st.mean(x[0] for x in v)/1e3:9.0f} wait_us {st.mean(x[1] for x in v)/1e3:9.0f} turns {st.mean(x[2] for x in v):7.1f} u {st.mean(x[3] for x in v):5.1f} s {st.mean(x[4] for x in v):5.1f} flt {st.mean(x[5] for x in v):7.1f}")
sys.stdout.flush()
