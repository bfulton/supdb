"""Run the test binaries of a sanitizer's build: scripts/tsan.sh's and
scripts/asan.sh's second half.

    what=$(python3 scripts/sanbins.py --build [BINARY[::TESTS]=REASON ...])
    cargo test $what --no-run --message-format=json ... |
        python3 scripts/sanbins.py NAME REPORT OUT [BINARY[::TESTS]=REASON ...]

Every test binary the crate has is run, so that a new file of tests joins by
being there. What is left out is named on the command line with its reason,
a whole binary, which is not built either, or tests of it (TESTS, one's name
or a shell pattern of several), and a name the crate has no binary or no test
of is a failure, so that no name outlives what it was for. NAME is the
group's, REPORT the text a report of the sanitizer begins with, OUT the
directory the logs go to.

SAN_LEG names what one machine of several builds and runs, in words between
spaces: binaries, `K/N` after one for the K-th of N parts of its tests, and
`but` before the names for every binary other than those. A test's part is a
checksum of its name, so each test is of one. `red` is scripts/tsan.sh's word.
CI's legs are .github/workflows/main.yml's, which tests/source.rs holds to
every binary once. By hand, SAN_LEG="settle share" is those two.

A binary fails by a report, by a line that says the sanitizer's own runtime
failed (DIED), by its exit, and by running no test ("did not
run" is a failure, not a pass), and a part of one by running another number
of tests than are its own. Two run at a time, each in a TMPDIR of its own,
which is removed after it. What a failed one's log says is printed
(scripts/said.py).
"""
import fnmatch
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from said import said

# A binary still running after this many seconds is a hang, and named as one
# before the job that runs it is at its limit (main.yml), one that waited for
# another to end included: the longest takes 21 minutes, behind a build of 9.
HANG = 40 * 60


# What a sanitizer's runtime writes as it ends a process on a failure of its
# own, or on a signal. In a child that a test forked it is the one sign: the
# child's exit is what the options make it, and nothing after was checked.
DIED = re.compile(r"FATAL: \w*Sanitizer|\w*Sanitizer(?:: CHECK failed|:DEADLYSIGNAL)")


def said_of(log, report):
    """The log's words, a line each, below the verdict that names it."""
    text = log.read_text(errors="replace")
    died = DIED.search(text)
    if died and report not in text:
        report = died[0]
    return "\n" + "\n".join(said(text, report))


def crate():
    """The crate's test binaries by name, its own unit tests' as `lib`."""
    meta = ["cargo", "metadata", "--no-deps", "--format-version=1"]
    res = subprocess.run(meta, capture_output=True, text=True)
    if res.returncode:
        sys.exit(f"cargo names no test binaries:\n{res.stderr}")
    names = []
    for t in (t for p in json.loads(res.stdout)["packages"] for t in p["targets"]):
        if "test" in t["kind"]:
            names.append(t["name"])
        elif any(k.endswith("lib") for k in t["kind"]):
            names.append("lib")
    return sorted(names)


def of_leg(words, have):
    """What SAN_LEG's words run of the binaries `have`, in the order named: each
    with its part (K, N), or None for the whole of it."""
    if not words:
        return [(b, None) for b in have]
    named = [w for w in words if w != "red"]
    if named[:1] == ["but"]:
        named = named[1:]
        out = [(b, None) for b in have if b not in named]
    else:
        out = []
        for w in named:
            part = re.fullmatch(r"([1-9]\d*)/([1-9]\d*)", w)
            if part and out and out[-1][1] is None and int(part[1]) <= int(part[2]):
                out[-1] = (out[-1][0], (int(part[1]), int(part[2])))
            else:
                out.append((w, None))
        named = [b for b, _ in out]
    wrong = [w for w in named if w not in have]
    if wrong or not out:
        sys.exit(f"SAN_LEG={' '.join(words)}: no test binary: {' '.join(wrong) or 'none is named'}")
    return out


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


def not_there(wrong):
    if wrong:
        sys.exit("left out by a name that is not there:\n  " + "\n  ".join(wrong))


def left_out(args, have):
    """The whole binaries, and by binary the names and patterns of tests, the
    arguments leave out, each with its reason."""
    whole, tests, wrong = {}, {}, []
    for a in args:
        name, _, reason = a.partition("=")
        b, _, test = name.partition("::")
        if not reason or b not in have:
            wrong.append(f"{name}: no such binary, or no reason")
        elif test:
            tests.setdefault(b, {})[test] = reason
        else:
            whole[b] = reason
    not_there(wrong)
    return whole, tests


def listed(path):
    """The tests a binary has."""
    lines = subprocess.run([path, "--list"], capture_output=True, text=True).stdout.splitlines()
    return {l[: -len(": test")] for l in lines if l.endswith(": test")}


def skips_of(b, path, named):
    """The tests of a binary its patterns leave out, each with its reason."""
    have, out, wrong = listed(path), {}, []
    for t, why in named.items():
        hit = fnmatch.filter(have, t)
        if not hit:
            wrong.append(f"{b}::{t}: no such test")
        out.update(dict.fromkeys(hit, why))
    not_there(wrong)
    return out


def run(name, path, skips, part, report, log):
    """One binary run, or a part of it: what is wrong with it, or None, how many
    tests passed, and its summary."""
    args = [path] + [x for t in skips for x in ("--skip", t)] + (["--exact"] if skips else [])
    if part:
        k, n = part
        mine = sorted(t for t in listed(path) - set(skips) if zlib.crc32(t.encode()) % n == k - 1)
        if not mine:
            return f"{name}: has no test", 0, ""
        args = [path, "--exact", *mine]
    began = time.monotonic()
    tmp = os.path.realpath(tempfile.mkdtemp(prefix=f"{log.stem}.", dir=log.parent))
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
    died = len(DIED.findall(text))
    res = re.search(r"^test result: (\w+)\. (\d+) passed(?:; \d+ failed; (\d+) ignored)?", text, re.M)
    passed = int(res[2]) if res else 0
    ended = f"{name}: {passed} passed in {time.monotonic() - began:.0f} s"
    wrong = None
    if reports:
        wrong = f"{name}: {reports} reports ({log})"
    elif died:
        wrong = f"{name}: the sanitizer's own runtime failed, {died} times ({log})"
    elif not res:
        wrong = f"{name}: did not run to its end (exit {code}; {log})"
    elif code != 0:
        wrong = f"{name}: its tests failed (exit {code}; {log})"
    elif not passed:
        wrong = f"{name}: ran no test ({log})"
    elif part and passed + int(res[3] or 0) != len(mine):
        wrong = f"{name}: ran {passed} tests of the {len(mine)} that are its own ({log})"
    return wrong, passed, ended


def main():
    build = sys.argv[1] == "--build"
    have = crate()
    whole, patterns = left_out(sys.argv[2 if build else 4 :], have)
    words = os.environ.get("SAN_LEG", "").split()
    leg = of_leg(words, have)
    todo = [(b, part) for b, part in leg if b not in whole]
    if not todo:
        sys.exit(f"SAN_LEG={' '.join(words)}: nothing to run: {', '.join(whole[b] for b, _ in leg)}")
    if build:
        print(*dict.fromkeys("--lib" if b == "lib" else f"--test {b}" for b, _ in todo))
        return
    group, report, out = sys.argv[1:4]
    out = Path(out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    bins = built(sys.stdin)
    lost = sorted({b for b, _ in todo} - set(bins))
    if lost:
        sys.exit(f"{group}: the build made no test binary {', '.join(lost)}")
    for b, _ in leg:
        if b in whole:
            print(f"{group}: {b} is not run: {whole[b]}")
    skips = {b: skips_of(b, bins[b], patterns[b]) for b in sorted({b for b, _ in todo}) if b in patterns}
    for b, named in skips.items():
        for why in dict.fromkeys(named.values()):
            of = sorted(t for t, w in named.items() if w == why)
            print(f"{group}: {b}: not run: {why}: {', '.join(of)}")
    sys.stdout.flush()
    # Each said as it ends, so that a job's log shows where it stands.
    bad, ran = [], []
    # Two binaries run at a time, and a verdict is its lines and nothing between.
    say = threading.Lock()

    def one(a):
        b, part = a
        name = f"{b} {part[0]}/{part[1]}" if part else b
        log = out / f"{name.replace(' ', '-').replace('/', 'of')}.log"
        wrong, passed, ended = run(name, bins[b], sorted(skips.get(b, {})), part, report, log)
        text = f"{group}: {wrong or ended}" + (said_of(log, report) if wrong and ended else "")
        with say:
            print(text, flush=True)
            ran.append(passed)
            if wrong:
                bad.append(wrong)

    with ThreadPoolExecutor(2) as pool:
        list(pool.map(one, todo))
    of = f"{len(todo)} binaries" + (f" of the leg `{' '.join(words)}`" if words else "")
    if bad:
        sys.exit(f"{group}: {len(bad)} of {of} failed, {sum(ran)} tests passed:\n  " + "\n  ".join(bad))
    print(f"{group}: ok ({of}, {sum(ran)} tests, no report)")


main()
