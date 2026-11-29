# Move every thread of process PID named NAME onto CPU, as soon as seen.
import os, sys, time
pid, name, cpu = int(sys.argv[1]), sys.argv[2], int(sys.argv[3])
seen = set(); moved = 0
while os.path.exists(f"/proc/{pid}"):
    try:
        for t in os.listdir(f"/proc/{pid}/task"):
            if t in seen: continue
            try:
                comm = open(f"/proc/{pid}/task/{t}/comm").read().strip()
            except OSError:
                continue
            if comm == name:
                try:
                    os.sched_setaffinity(int(t), {cpu}); moved += 1
                except OSError:
                    pass
                seen.add(t)
            elif comm != name and not comm.startswith("cipher"):
                pass
    except OSError:
        break
    time.sleep(0.0005)
print("moved", moved, file=sys.stderr)
