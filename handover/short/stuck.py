#!/usr/bin/env python3
"""stuck.py BINARY LIMIT_MB HELD_MB AFTER_S OUT NAME...: each test alone in a memory group of LIMIT_MB with HELD_MB of it held by
another program, all at once; one that has not ended after AFTER_S seconds has every thread's stack taken by gdb, then is killed."""
import os, re, signal, subprocess, sys, time
binary, limit, held, after, out = sys.argv[1], int(sys.argv[2]) << 20, int(sys.argv[3]), float(sys.argv[4]), sys.argv[5]
os.makedirs(out, exist_ok=True)
v1 = [l.strip().split(":", 2)[2] for l in open("/proc/self/cgroup") if ":memory:" in l]
base = "/sys/fs/cgroup/memory" + v1[0]
def put(p, w):
    with open(p, "w") as f: f.write(str(w))
runs = []
for n, name in enumerate(sys.argv[6:]):
    d = f"{base}/stuck-{os.getpid()}-{n}"; os.makedirs(d); put(f"{d}/memory.limit_in_bytes", limit)
    enter = lambda d=d: put(f"{d}/cgroup.procs", 0)
    code = f"import time\nx = [b'\\x07' * (1 << 20) for _ in range({held})]\nprint('held', flush=True)\ntime.sleep(1e9)"
    h = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, preexec_fn=enter)
    assert h.stdout.readline() == b"held\n"
    log = os.path.join(out, re.sub(r"\W+", "_", name)); tmp = log + ".tmp"; os.makedirs(tmp, exist_ok=True)
    def enter2(d=d):
        put(f"{d}/cgroup.procs", 0); put("/proc/self/oom_score_adj", 1000)
    p = subprocess.Popen([binary, "--exact", name, "--test-threads", "1", "--nocapture"], stdin=subprocess.DEVNULL, stdout=open(log + ".log", "w"),
                         stderr=subprocess.STDOUT, env={**os.environ, "TMPDIR": tmp, "RUST_BACKTRACE": "0"}, preexec_fn=enter2, start_new_session=True)
    runs.append((name, d, h, p, log, tmp))
t = time.time()
while time.time() - t < after and any(r[3].poll() is None for r in runs): time.sleep(0.2)
for name, d, h, p, log, tmp in runs:
    if p.poll() is None:
        # The reader of the stacks is outside the group: its own memory is not the test's.
        with open(log + ".bt", "w") as f:
            subprocess.run(["gdb", "-p", str(p.pid), "-batch", "-ex", "set pagination off", "-ex", "thread apply all bt 30"], stdout=f, stderr=subprocess.STDOUT, timeout=120)
        os.killpg(p.pid, signal.SIGKILL); p.wait(); print("STUCK", name)
    else:
        print("ended", p.returncode, name)
    h.kill(); h.wait(); time.sleep(0.1)
    subprocess.run(["rm", "-rf", tmp])
    try: os.rmdir(d)
    except OSError as e: print("left", d, e)
