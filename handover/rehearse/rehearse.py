"""rehearse.py [ROW...]: each row of final_rows.py at 10,000 keys with one rep, by that script's own command, held by its own
checks and by `bench gate`. Run from bench/ of a clean tree whose release binary is built. OUT takes the rows."""
import importlib.util, json, os, re, shutil, subprocess, sys, time
spec = importlib.util.spec_from_file_location("final_rows", "scripts/final_rows.py")
fr = importlib.util.module_from_spec(spec); spec.loader.exec_module(fr)
OUT = os.environ.get("OUT", "/tmp/rehearse/out")
bench = os.path.join(fr.out_of(["sh", "scripts/target.sh"]), "release", "bench")
print("stamp", fr.out_of([bench, "stamp"])[:60], "| bare mount:", fr.unflushed_here(os.path.dirname(bench)), flush=True)
names = sys.argv[1:] or [n for n, r in fr.rows().items() if isinstance(r, fr.Row)]
seen, bad = {}, 0
for name in names:
    row = fr.rows()[name]
    row.top = 10_000
    row.bottom = 10_000 if row.bottom else None
    row.extra += ["--reps", "1"]
    kind = (row.limit, row.arms, tuple(row.extra), row.scale, row.first)
    if kind in seen:
        print(f"{name}: of the same kind as {seen[kind]}", flush=True)
        continue
    seen[kind] = name
    t, dir_ = time.time(), os.path.join(OUT, name)
    out, stores = os.path.join(dir_, "runs"), os.path.join(dir_, "stores")
    shutil.rmtree(dir_, ignore_errors=True); os.makedirs(stores)
    scale = ["--scale", row.scale] + (["--bound", str(row.limit)] if row.limit else [])
    plan = fr.out_of([bench, "run", *scale, *row.options([]), "--print-plan"])
    rungs = [int(n) for n in re.search(r"^rungs (\S+)", plan, re.M)[1].split(",")]
    roster = re.search(r"^arms (\S+)", plan, re.M)[1].split(",")
    passes = re.search(r"^passes (\S+)", plan, re.M)[1].split(",")
    unknown = [p for p in passes if p not in fr.WRITES]
    arms = fr.arms_of(row, roster)
    cmd = fr.command(row, arms, bench, out, None)
    with open(os.path.join(dir_, "log"), "w") as log:
        log.write("+ " + " ".join(cmd) + "\n"); log.flush()
        code = subprocess.run(cmd, cwd=fr.HERE, env={**os.environ, "TMPDIR": stores}, stdin=subprocess.DEVNULL, stdout=log, stderr=log).returncode
    path, killed = fr.found_row(out)
    if path is None:
        print(f"{name}: NO ROW, exit {code}, unknown passes {unknown}; log {dir_}/log", flush=True); bad += 1
        continue
    row_ = json.load(open(path))
    no = fr.wrong(row, arms or roster, rungs, passes, row_)
    series = os.path.join(dir_, "no-series") if row.first else "runs"
    asked = ["--pass-limit", str(row.pass_limit())] if row.pass_limit() else []
    gate = subprocess.run([bench, "gate", path, "--runs", series, "--cut", *asked], cwd=fr.HERE, capture_output=True, text=True)
    stands, words = fr.verdict(gate.returncode)
    good = not (code or killed or no or unknown or not stands)
    bad += not good
    print(f"{name}: {'ok' if good else 'NOT OK'} in {time.time()-t:.0f} s: exit {code}, killed {killed}, unknown {unknown}, arms {len(arms or roster)}, rungs {rungs}, wrong {no[:12]}, gate {gate.returncode} ({words})", flush=True)
    for l in fr.told(gate.stdout)[:12]: print("   ", l[:220], flush=True)
    shutil.rmtree(stores, ignore_errors=True)
print(f"REHEARSED {len(seen)} kinds, {bad} not ok", flush=True)
