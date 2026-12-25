"""Duets of the instrumented builds: when each side's flush returned, when its
segment was published, and what its reads were answered by, by variant."""
import collections, glob, importlib.util, math, os, statistics as st, sys
sp = importlib.util.spec_from_file_location("duet", os.path.join(os.path.dirname(os.path.abspath(__file__)), "duet.py"))
duet = importlib.util.module_from_spec(sp); sp.loader.exec_module(duet)
B, H = (sorted(glob.glob(d + "/*")) for d in sys.argv[1:3])
size, runs = sys.argv[3], int(sys.argv[4])
variants = {v: dict(x.split("=") for x in v.split(",") if "=" in x) for v in sys.argv[5:]}
errs = []
real = duet.shutil.rmtree
def keep(root, **k):
    errs.clear()
    for place in "01":
        d = os.path.join(root, place)
        side = "base" if os.path.realpath(os.path.join(d, "bench")).startswith(os.path.realpath(sys.argv[1])) else "head"
        errs.append((side, open(os.path.join(d, "err")).read()))
    real(root, **k)
duet.shutil.rmtree = keep
os.environ["MARKS"] = "1"
pairs = collections.defaultdict(list)
got = collections.defaultdict(lambda: collections.defaultdict(list))
for i in range(runs):
    for name, env in variants.items():
        os.environ.update(env)
        out = duet.run((B[i % len(B)], H[i % len(H)]), f"supdb:multi:{size}", 3, i)
        for k in env: del os.environ[k]
        g = got[name]
        for q, v in out.items():
            if "per_s" in q: g["ratio " + q.replace("multi ", "")].append(100 * (math.exp(st.fmean(v)) - 1))
        g_reads = [100 * (math.exp(st.fmean(v)) - 1) for q, v in out.items() if "reads_per_s_1t" in q]
        line = {"ratio": g_reads[0] if g_reads else 0.0}
        for side, e in errs:
            lines = e.splitlines()
            at = [i for i, l in enumerate(lines) if l.startswith("ticks ")][-1]  # the timed pass, not the warm-up
            t = [int(x) for x in lines[at].split()[3:]]
            m = [int(x) for x in [l for l in lines[:at] if l.startswith("marks ")][-1].split()[1:]]
            t0, land = t[0], m[10]
            n = sum(x <= land for x in t)
            for k, v in (("answered", m[0]), ("named0", m[12]), ("returned", m[13]), ("synced", m[4]), ("ordsynced", m[5]), ("published", land)):
                g[f"{side} {k} ms"].append((v - t0) / 1e6 if v else float("nan"))
            g[f"{side} table reads"].append(128 * max(0, n - 1))
            if n > 8: g[f"{side} table ns"].append((t[n - 1] - t[0]) / (128 * (n - 1)))
            slices = [0] * 21
            for x in t[1:]: slices[min(20, int((x - t0) / 10e6))] += 128
            u = [int(x) for x in [l for l in lines[:at] if l.startswith("usage ")][-1].split()[1:]]
            line[side] = (land - t0) / 1e6, (m[4] - t0) / 1e6 if m[4] else 0.0, (t[-1] - t0) / 1e6, "flt %d cpu %.0f sys %.1f others %.1f" % (u[0], u[1] / 1e3, u[2] / 1e3, (u[4] - u[1]) / 1e3), " ".join("%.1f" % (k / 10e3) for k in slices[:20])
            if len(line) == 3: pairs[name].append(line)
            g[f"{side} segment ns"].append((t[-1] - t[len(t) // 2]) / (128 * (len(t) - 1 - len(t) // 2)))
for name, ls in pairs.items():
    print(f"-- runs {size} [{name}]: ratio; head published, synced, pass ms, the reading thread's faults, its CPU and system ms, the other threads' CPU ms, M reads/s by 10 ms; base the same")
    for l in sorted(ls, key=lambda l: l["ratio"]):
        print("%6.1f | %6.1f %6.1f %5.0f %s [%s]\n       | %6.1f %6.1f %5.0f %s [%s]" % ((l["ratio"],) + l["head"] + l["base"]))
for name, g in got.items():
    print(f"== {size} [{name}]: median, quartiles, of {runs}")
    for k, v in g.items():
        v = sorted(x for x in v if x == x)
        if v: print(f"{k:24} {st.median(v):10.2f}   {v[len(v)//4]:10.2f} {v[(3*len(v))//4]:10.2f}   " + (" ".join(f"{x:.0f}" for x in v) if "ratio" in k or "published" in k else ""))
