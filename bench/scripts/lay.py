"""PROBE, never to be joined: BASE_DIR HEAD_DIR RUNS PAIR...; a pair is
NAME:SIDE,SIDE:duet|solo, a side b (base) or h (head) with its PROBE_WAKE."""
import glob, json, math, os, random, re, shutil, statistics as st, subprocess, sys, tempfile, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import duet

T = "/sys/kernel/tracing/"
TRACED = {}

def put(f, v):
    with open(T + f, "w") as h:
        h.write(v)

def trace_on(cpu):
    put("tracing_on", "0"); put("trace", ""); put("buffer_size_kb", "30000"); put("tracing_cpumask", f"{1 << cpu:x}")
    put("trace_clock", "mono")
    for e in ("sched_switch", "sched_wakeup", "sched_waking"):
        put(f"events/sched/{e}/enable", "1")
    put("tracing_on", "1")

def trace_off(pids, show, key):
    put("tracing_on", "0")
    owner, win, ev = {}, {}, []
    for l in open(T + "trace", errors="replace"):
        m = re.match(r"\s*(.+)-(\d+)\s+\[(\d+)\]\s+(\S+)\s+([\d.]+): (\w+): (.*)", l)
        if not m:
            continue
        t, kind, rest = float(m[5]) * 1e3, m[6], m[7]
        if kind == "tracing_mark_write":
            w = rest.split()
            if w[0] == "phase":
                win.setdefault(int(w[2]), []).append((w[1], t))
                for x in w[3].split(","):
                    owner[int(x)] = int(w[2])
            continue
        ev.append((t, kind, rest))
    side = {p: s for s, p in enumerate(pids)}
    # the last before/after of each
    at = {side[p]: ([t for w, t in v if w == "before"][-1], [t for w, t in v if w == "after"][-1]) for p, v in win.items() if p in side}
    lo, hi = max(a for a, _ in at.values()), min(b for _, b in at.values())
    who = {p: ("base", "head")[s] for p, s in side.items()}
    def name(comm, pid):
        if pid in who:
            return who[pid]
        if owner.get(pid) in who:
            return f"{comm.replace('supdb-', '')}.{who[owner[pid]]}"
        return "system"
    out = {"out": {}, "turns": {}, "len": {}, "back": {}}
    on, prev, lines, wokeby = {}, None, [], {}
    last_out = {}
    for t, kind, rest in ev:
        if not lo <= t <= hi:
            continue
        if kind == "sched_switch":
            m = re.match(r"prev_comm=(.*) prev_pid=(\d+) prev_prio=\d+ prev_state=(\S+) ==> next_comm=(.*) next_pid=(\d+)", rest)
            a, b = name(m[1], int(m[2])), name(m[4], int(m[5]))
            tid = {"a": int(m[2]), "b": int(m[5])}
            if a in ("base", "head"):
                k = (a, b if b != a else a)
                out["out"][k] = out["out"].get(k, 0) + 1
                if tid["a"] in on:
                    out["len"].setdefault(a, []).append(t - on.pop(tid["a"]))
                last_out[a] = b
            if b in ("base", "head"):
                on[tid["b"]] = t
                k = (f"after {prev}:", a, "->", b)
                out["back"][k] = out["back"].get(k, 0) + 1
            if a in ("base", "head"):
                prev = a
            lines.append(f"{t-lo:9.3f} {a}:{m[2]} {m[3]} -> {b}:{m[5]}")
        elif kind == "sched_wakeup":
            m = re.match(r"comm=(.*) pid=(\d+)", rest)
            lines.append(f"{t-lo:9.3f}      wakes {name(m[1], int(m[2]))}:{m[2]}")
    TRACED.setdefault(key, []).append(out)
    if show:
        print("\n".join(lines[:260]))

def go(bins, wakes, mode, test, cpu, i, key):
    first, places = i % 2, (0, 1) if i // 2 % 2 else (1, 0)
    arm, passes, size = test.split(":")
    root = tempfile.mkdtemp(prefix="supdb-duet-")
    try:
        page = os.path.join(root, "page")
        open(page, "wb").write(bytes(4096))
        procs = [None, None]
        traced = mode.startswith("trace")
        if traced:
            trace_on(cpu)
        for side in (first, 1 - first):
            d = os.path.join(root, str(places[side]))
            os.makedirs(os.path.join(d, "tmp"))
            os.symlink(duet.build(bins[side], i), os.path.join(d, "bench"))
            env = {k: v for k, v in os.environ.items() if not k.startswith(("SUPDB_", "BENCH_"))}
            env.update(TMPDIR=os.path.join(d, "tmp"), BENCH_DUET_RUN=str(i), PROBE_WAKE=wakes[side], BENCH_LAYOUT="tasks")
            if mode == "jit":
                env["BENCH_JITTER"] = str(random.Random(f"{i} {side}").randrange(20000))
            if mode.startswith("cold"):
                env["BENCH_COLD"] = mode[4:]
            if mode.startswith("lead"):
                env["BENCH_LEAD"] = mode[4:] or "1"
            if mode == "warm":
                env["BENCH_WARM"] = "1"
            if mode == "late" and side == 1:
                env["BENCH_LATE"] = "10000"
            if mode != "solo":
                if traced:
                    env["BENCH_MARK"] = T + "trace_marker"
                env["BENCH_DUET"] = f"{page}:{places[side]}"
            a = ["taskset", "-c", str(cpu), os.path.join(d, "bench"), "run", "--scale", "quick", "--reps", "1", "--min-pass-ms", "200",
                 "--arms", arm, "--top", size, "--bottom", size, "--passes", passes, "--out", d]
            procs[side] = subprocess.Popen(a, env=env, stdout=subprocess.DEVNULL, stderr=open(os.path.join(d, "err"), "wb"))
            if mode == "solo" and procs[side].wait():
                raise SystemExit("a side failed: " + open(os.path.join(d, "err")).read()[-800:])
        if traced:
            pids = [p.pid for p in procs]
            for p in procs:
                p.wait()
            trace_off(pids, mode == "traceshow" and i == 1, key)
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
            q["cold"] = [int(x) for x in re.findall(r"^layout cold \d+ cpu_us (\d+)", err, re.M)][-1:]
            q["parts"] = [[int(x) for x in l.split(",")] for l in re.findall(r"^layout parts (\S+)", err, re.M)][-1:]
            q["parts"] = q["parts"][0] if q["parts"] else []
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
        dirs = {"b": base, "h": head, **dict(x.split("=") for x in os.environ.get("LAY_DIRS", "").split())}
        r = go([dirs[a[0]], dirs[b[0]]], [a[1:] or "0", b[1:] or "0"], mode, ":".join(test) or "supdb-ingest:read:300000", cpu, i, p)
        all_[p].append(r)
for p, rs in all_.items():
    print("pair", p, "runs", len(rs))
    for q in sorted(rs[0][0]):
        if q in ("tasks", "load", "parts", "cold") or not (q.startswith("rate") or duet.judged(q)): continue
        x = [math.log(r[1][q] / r[0][q]) * (-1 if duet.lower(q) else 1) for r in rs if r[0].get(q) and r[1].get(q)]
        if len(x) < 3: continue
        m, e = st.mean(x), st.stdev(x) / len(x) ** 0.5
        print(f"  {q:34} {100*m:+6.2f} +- {100*e:4.2f}  median {100*st.median(x):+6.2f}  even {100*st.mean(x[::2]):+5.2f} odd {100*st.mean(x[1::2]):+5.2f} place0 {100*st.mean([v for k, v in enumerate(x) if k//2%2==0]):+5.2f} place1 {100*st.mean([v for k, v in enumerate(x) if k//2%2]):+5.2f}")
    if "rate1" in rs[0][0]: print("  absolute rate1, medians", [round(st.median(r[s]["rate1"] for r in rs)) for s in (0, 1)], "mean of logs", [round(100 * st.mean(math.log(r[s]["rate1"]) for r in rs), 2) for s in (0, 1)])
    if rs[0][0]["cold"]: print("  a walk's cpu_us", [round(st.mean(r[s]["cold"][0] for r in rs)) for s in (0, 1)])
    k = min(len(r[s]["parts"]) for r in rs for s in (0, 1))
    if k: print("  cpu a part of 15000 reads, head over base in percent", [round(100 * st.mean(math.log(max(1, r[1]["parts"][i]) / max(1, r[0]["parts"][i])) for r in rs), 1) for i in range(k)])
    if k: print("  cpu_us a part, base", [round(st.mean(r[0]["parts"][i] for r in rs)) for i in range(k)])
    for what in ("load", "tasks"):
        for side in (0, 1):
            for c in rs[0][side][what]:
                v = [r[side][what][c] for r in rs if c in r[side][what]]
                print(f"    {what} side {side} {c:16} run_us {st.mean(x[0] for x in v)/1e3:9.0f} wait_us {st.mean(x[1] for x in v)/1e3:9.0f} turns {st.mean(x[2] for x in v):7.1f} u {st.mean(x[3] for x in v):5.1f} s {st.mean(x[4] for x in v):5.1f} flt {st.mean(x[5] for x in v):7.1f}")
    if ":trace" in p:
        n = len(rs)
        mine = TRACED[p]
        for what in ("out", "back"):
            ks = sorted({k for o in mine for k in o[what]}, key=str)
            for k in ks:
                v = sum(o[what].get(k, 0) for o in mine) / n
                if v >= 0.3: print(f"    trace {what} {' '.join(k):50} {v:7.1f}")
        for a in ("base", "head"):
            v = sorted(x for o in mine for x in o["len"].get(a, []))
            h = [0] * 9
            for x in v: h[min(8, int(x * 2))] += 1
            print(f"    trace turns {a} n {len(v)/n:.1f} mean ms {st.mean(v):.2f} by half ms", [round(x / n, 1) for x in h])
print("sched", subprocess.run("uname -r; cat /sys/kernel/debug/sched/base_slice_ns /sys/kernel/debug/sched/features /proc/sys/kernel/sched_autogroup_enabled /sys/kernel/debug/sched/preempt; grep -E 'CONFIG_HZ=' /boot/config-$(uname -r)", shell=True, capture_output=True, text=True).stdout)
sys.stdout.flush()
