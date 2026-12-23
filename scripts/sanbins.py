"""Run every test binary of a sanitizer's build: scripts/tsan.sh's and
scripts/asan.sh's second half.

    cargo test --tests --no-run --message-format=json ... |
        python3 scripts/sanbins.py NAME REPORT OUT [BINARY[::TESTS]=REASON ...]

Every binary the build made is run, so that a new file of tests joins by
being there. What is left out is named on the command line with its reason,
a whole binary or tests of it (TESTS, one's name or a shell pattern of
several), and a name the build has no binary or no test of is a failure, so
that no name outlives what it was for. NAME is the
group's, REPORT the text a report of the sanitizer begins with, OUT the
directory the logs go to.

A binary fails by a report, by its exit, and by running no test ("did not
run" is a failure, not a pass). Two run at a time, each in a TMPDIR of its
own, which is removed after it. SAN_ONLY, a list of names between spaces,
runs those alone, by hand.
"""
import fnmatch
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# A binary still running after this many seconds is a hang.
HANG = 90 * 60


def built(lines):
    """The build's test binaries by name, or an exit where it failed."""
    bins, done = {}, False
    for line in lines:
        if not line.startswith("{"):
            continue
        m = json.loads(line)
        if m.get("reason") == "build-finished":
            done = m["success"]
        if m.get("reason") == "compiler-artifact" and m.get("executable"):
            # The crate's own is of the kinds it is built as (`rlib`, `cdylib`).
            kind = m["target"]["kind"]
            lib = any(k.endswith("lib") for k in kind)
            if m["profile"]["test"] and (lib or "test" in kind):
                name = "lib" if lib else m["target"]["name"]
                bins[name] = m["executable"]
    if not done:
        sys.exit("the build failed")
    return bins


def left_out(args, bins):
    """The whole binaries and the tests by binary the arguments leave out."""
    whole, tests, wrong = {}, {}, []
    for a in args:
        name, _, reason = a.partition("=")
        b, _, test = name.partition("::")
        if not reason or b not in bins:
            wrong.append(f"{name}: no such binary, or no reason")
        elif test:
            tests.setdefault(b, {})[test] = reason
        else:
            whole[b] = reason
    for b, named in tests.items():
        listed = subprocess.run([bins[b], "--list"], capture_output=True, text=True)
        have = {l[: -len(": test")] for l in listed.stdout.splitlines() if l.endswith(": test")}
        for t in list(named):
            why = named.pop(t)
            hit = sorted(fnmatch.filter(have, t))
            if not hit:
                wrong.append(f"{b}::{t}: no such test")
            for h in hit:
                named[h] = why
    if wrong:
        sys.exit("left out by a name that is not there:\n  " + "\n  ".join(wrong))
    return whole, tests


def run(name, path, skips, report, out):
    """One binary run: what is wrong with it, or None, and its summary."""
    log = out / f"{name}.log"
    args = [path] + [x for t in skips for x in ("--skip", t)] + (["--exact"] if skips else [])
    began = time.monotonic()
    tmp = os.path.realpath(tempfile.mkdtemp(prefix=f"{name}.", dir=out))
    try:
        with open(log, "wb") as f:
            code = subprocess.run(
                args, stdout=f, stderr=f, env={**os.environ, "TMPDIR": tmp}, timeout=HANG
            ).returncode
    except subprocess.TimeoutExpired:
        code = f"none in {HANG} s"
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    text = log.read_text(errors="replace")
    reports = text.count(report)
    res = re.search(r"^test result: (\w+)\. (\d+) passed", text, re.M)
    passed = int(res[2]) if res else 0
    said = f"{name}: {passed} passed in {time.monotonic() - began:.0f} s"
    if reports:
        return f"{name}: {reports} reports ({log})", said
    if not res:
        return f"{name}: did not run to its end (exit {code}; {log})", said
    if code != 0:
        return f"{name}: its tests failed (exit {code}; {log})", said
    if not passed:
        return f"{name}: ran no test ({log})", said
    return None, said


def told(log, report):
    """What a failing binary's log says of it, for a job whose disk is gone
    with it: each failure, panic and watchdog's line and the first report
    whole, with the log's last lines."""
    lines = log.read_text(errors="replace").splitlines()
    keep = set(range(max(0, len(lines) - 15), len(lines)))
    for i, l in enumerate(lines):
        if re.search(r"\.\.\. FAILED$|panicked at |^watchdog: ", l):
            keep.update(range(i, min(i + 4, len(lines))))
    first = next((i for i, l in enumerate(lines) if report in l), None)
    if first is not None:
        keep.update(range(first, min(first + 90, len(lines))))
    return "\n".join("  " + lines[i][:300] for i in sorted(keep))


def main():
    group, report, out, *leave = sys.argv[1:]
    out = Path(out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    bins = built(sys.stdin)
    if "lib" not in bins or len(bins) < 2:
        sys.exit(f"{group}: the build made no test binaries: {sorted(bins)}")
    whole, tests = left_out(leave, bins)
    for b, why in sorted(whole.items()):
        print(f"{group}: {b} is not run: {why}")
    for b, named in sorted(tests.items()):
        for why in dict.fromkeys(named.values()):
            of = sorted(t for t, w in named.items() if w == why)
            print(f"{group}: {b}: not run: {why}: {', '.join(of)}")
    only = os.environ.get("SAN_ONLY", "").split()
    todo = [b for b in sorted(bins) if b not in whole and (not only or b in only)]
    if not todo:
        sys.exit(f"{group}: nothing to run")
    # Each said as it ends, so that a job's log shows where it stands.
    bad = []

    def one(b):
        wrong, said = run(b, bins[b], sorted(tests.get(b, {})), report, out)
        print(f"{group}: {wrong or said}", flush=True)
        if wrong:
            bad.append(wrong)
            print(f"{group}: {b}'s log:\n{told(out / f'{b}.log', report)}", flush=True)
        return said

    with ThreadPoolExecutor(2) as pool:
        list(pool.map(one, todo))
    if bad:
        sys.exit(f"{group}: {len(bad)} of {len(todo)} binaries failed:\n  " + "\n  ".join(bad))
    print(f"{group}: ok ({len(todo)} binaries, no report)")


main()
