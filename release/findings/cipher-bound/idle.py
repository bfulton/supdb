import os, time
os.sched_setaffinity(0, {3})
os.sched_setscheduler(0, os.SCHED_IDLE, os.sched_param(0))
t0=time.monotonic(); last=t0; gaps=[]
while time.monotonic()-t0 < 3:
    now=time.monotonic()
    if now-last > 0.002: gaps.append(now-last)
    last=now
print("gaps>2ms", len(gaps), "max", max(gaps) if gaps else 0, "sum", sum(gaps))
