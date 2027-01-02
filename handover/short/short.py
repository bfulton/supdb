#!/usr/bin/env python3
"""short.py BINARY LIMIT_MB HELD_MB JOBS OUT [NAME...]: every unit test of BINARY alone in a memory group of LIMIT_MB with HELD_MB
of it held by another program, as on a machine short of memory. One that fails runs three times more so, and three times with the
memory free. OUT takes each failing run's words. Root, cgroup v1 or v2."""
import concurrent.futures as cf, os, re, signal, subprocess, sys, threading, time
binary, limit, held, jobs, out = sys.argv[1], int(sys.argv[2]) << 20, int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
os.makedirs(out, exist_ok=True)
v1 = [l.strip().split(":", 2)[2] for l in open("/proc/self/cgroup") if ":memory:" in l]
base = ("/sys/fs/cgroup/memory" + v1[0]) if v1 else "/sys/fs/cgroup"
cap = "memory.limit_in_bytes" if v1 else "memory.max"
def put(path, word):
    with open(path, "w") as f:
        f.write(str(word))
def group(n, full):
    d = f"{base}/short-{os.getpid()}-{n}"
    os.makedirs(d, exist_ok=True)
    put(f"{d}/{cap}", limit if full else -1 if v1 else "max")
    holder = None
    if full:
        code = f"import time\nx = [b'\\x07' * (1 << 20) for _ in range({held})]\nprint('held', flush=True)\ntime.sleep(1e9)"
        def enter():
            put(f"{d}/cgroup.procs", 0)
        holder = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, preexec_fn=enter)
        assert holder.stdout.readline() == b"held\n"
    return d, holder
def run(name, d, tag):
    log = os.path.join(out, re.sub(r"\W+", "_", name)[-150:] + f".{tag}")
    tmp = log + ".tmp"; os.makedirs(tmp, exist_ok=True)
    def enter():
        put(f"{d}/cgroup.procs", 0)
        # Where the group runs out, the test is what the kernel ends.
        put("/proc/self/oom_score_adj", 1000)
    with open(log, "w") as f:
        p = subprocess.Popen([binary, "--exact", name, "--test-threads", "1", "--nocapture"], stdin=subprocess.DEVNULL, stdout=f, stderr=f,
                             env={**os.environ, "TMPDIR": tmp, "RUST_BACKTRACE": "0"}, preexec_fn=enter, start_new_session=True)
        try:
            rc = p.wait(300)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL); p.wait(); rc = "timeout"
    subprocess.run(["rm", "-rf", tmp])
    words = [l.strip() for l in open(log, errors="replace") if "panicked at" in l or "memory allocation" in l or "premise" in l]
    if rc == 0:
        os.remove(log)
    return rc, " | ".join(words)[:300]
names = sys.argv[6:] or [l[: -len(": test")] for l in subprocess.run([binary, "--list"], capture_output=True, text=True).stdout.splitlines() if l.endswith(": test")]
print(f"{len(names)} tests, {held} of {limit >> 20} MB held, {jobs} at a time", flush=True)
local, lock, made = threading.local(), threading.Lock(), []
def one(name):
    if not hasattr(local, "g"):
        with lock:
            n = len(made); made.append(None)
        local.g = [group(f"{n}-full", True), group(f"{n}-free", False)]
        made[n] = local.g
    (full, _), (free, _) = local.g
    rc, words = run(name, full, "first")
    if rc == 0:
        return None
    more = [run(name, full, f"short{i}")[0] for i in range(3)]
    calm = [run(name, free, f"free{i}")[0] for i in range(3)]
    return name, rc, more, calm, words
t = time.time()
bad = []
try:
    with cf.ThreadPoolExecutor(jobs) as ex:
        for i, r in enumerate(ex.map(one, names)):
            if r:
                bad.append(r)
                print(f"{r[0]}: {r[1]}, again {r[2]}, with memory free {r[3]}: {r[4]}", flush=True)
            if i % 200 == 199:
                print(f"-- {i + 1} done, {time.time() - t:.0f} s", flush=True)
finally:
    for g in made:
        for d, holder in g or []:
            if holder:
                holder.kill(); holder.wait()
            time.sleep(0.05)
            try: os.rmdir(d)
            except OSError as e: print("left", d, e)
print(f"DONE {len(names)} tests in {time.time() - t:.0f} s: {len(bad)} failed at first", flush=True)
