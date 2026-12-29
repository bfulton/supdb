#!/usr/bin/env python3
"""Run a tier's groups of scripts/check.sh and hold them to a time limit.

    python3 scripts/tier.py NAME MINUTES GROUP...   (0 minutes: timed, no limit)
    python3 scripts/tier.py --self-test

`sh scripts/check.sh dev|ci|main` calls this. Every group runs, whichever
fails; at the limit what is running is killed and the tier fails, and either
way the slowest groups and test binaries are listed. The clock starts at
SUPDB_TIER_START (seconds since the epoch) where a CI job's first step set it,
so set-up counts, and here otherwise. SUPDB_TIER_LEFT names what the caller
left out, which the verdict says did not run. Exit 1 for a failed group, 3 for a tier
past its limit.
"""

import itertools
import os
import re
import signal
import subprocess
import sys
import tempfile
import threading
import time

ANSI = re.compile(r"\x1b\[[0-9;]*m")
RUNNING = re.compile(r"^\s*Running (?:unittests )?(\S+)")
FINISHED = re.compile(r"^test result: .* finished in ([\d.]+)s")


def run(name, minutes, groups, command, out=sys.stdout):
    # The wall clock is read for a start handed in alone: it can be set.
    handed = os.environ.get("SUPDB_TIER_START")
    start = time.monotonic() - (time.time() - float(handed) if handed else 0)
    deadline = start + minutes * 60 if minutes else None
    took, binaries, failed = [], [], []
    late = False
    for g in groups:
        left = deadline - time.monotonic() if deadline else None
        if left is not None and left <= 0:
            late = True
            took.append((0.0, g + " (not started)"))
            continue
        began = time.monotonic()
        p = subprocess.Popen(
            command + [g],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
            start_new_session=True,
        )
        killed = threading.Event()

        def kill(p=p, killed=killed):
            killed.set()
            os.killpg(p.pid, signal.SIGKILL)

        timer = threading.Timer(left, kill) if left is not None else None
        if timer:
            timer.start()
        binary = None
        try:
            for line in p.stdout:
                out.write(line)
                out.flush()
                plain = ANSI.sub("", line)
                if m := RUNNING.match(plain):
                    binary = m.group(1)
                elif (m := FINISHED.match(plain)) and binary:
                    binaries.append((float(m.group(1)), f"{g}: {binary}"))
            code = p.wait()
        except KeyboardInterrupt:
            os.killpg(p.pid, signal.SIGKILL)
            raise
        finally:
            if timer:
                timer.cancel()
        took.append((time.monotonic() - began, g + (" (killed at the limit)" if killed.is_set() else "")))
        if killed.is_set():
            late = True
        elif code != 0:
            failed.append(g)
    total = time.monotonic() - start
    late = late or (deadline is not None and total > minutes * 60)
    print(f"\n=== tier {name}: {total / 60:.1f} min" + (f" of {minutes:g}" if minutes else "") + " ===", file=out)
    for secs, what in sorted(took, reverse=True):
        print(f"{secs:8.0f} s  {what}", file=out)
    if binaries:
        print("slowest test binaries:", file=out)
        for secs, what in sorted(binaries, reverse=True)[:8]:
            print(f"{secs:8.0f} s  {what}", file=out)
    if failed:
        print(f"tier {name}: failed: {' '.join(failed)}", file=out)
    if late:
        print(
            f"tier {name}: past its limit of {minutes:g} minutes. Make something above faster, "
            "move it to the main tier or delete it; the limit does not move.",
            file=out,
        )
    if left_out := os.environ.get("SUPDB_TIER_LEFT"):
        print(f"tier {name}: did not run: {left_out}", file=out)
    return 1 if failed else 3 if late else 0


def self_test():
    os.environ.pop("SUPDB_TIER_START", None)
    os.environ.pop("SUPDB_TIER_LEFT", None)
    script = (
        'case "$1" in ok) echo "     Running tests/a.rs (x)"; '
        'echo "test result: ok. 1 passed; finished in 7.50s";; bad) exit 5;; '
        "slow) sleep 30 & wait;; esac"
    )

    def go(minutes, *groups):
        with tempfile.TemporaryFile("w+") as f:
            code = run("t", minutes, groups, ["sh", "-c", script, "sh"], f)
            f.seek(0)
            return code, f.read()

    code, said = go(1, "ok")
    assert code == 0 and "8 s  ok: tests/a.rs" in said, (code, said)
    code, said = go(1, "bad", "ok")
    assert code == 1 and "failed: bad" in said and "ok: tests/a.rs" in said, (code, said)
    began = time.monotonic()
    code, said = go(0.01, "slow", "ok")
    assert code == 3 and "slow (killed at the limit)" in said, (code, said)
    assert "ok (not started)" in said and time.monotonic() - began < 10, said
    # Set-up before the runner counts, and no limit is no limit.
    os.environ["SUPDB_TIER_START"] = str(time.time() - 61)
    assert go(1, "ok")[0] == 3
    assert go(0, "ok")[0] == 0
    # A clock set an hour on while a group runs is no hour of it.
    del os.environ["SUPDB_TIER_START"]
    wall, hours = time.time, itertools.count()
    time.time = lambda: wall() + 3600 * next(hours)
    assert go(1, "ok")[0] == 0
    time.time = wall
    # What was left out is said of a green tier and of a red one.
    assert "did not run" not in go(0, "ok")[1]
    os.environ["SUPDB_TIER_LEFT"] = "that"
    for group, end in (("ok", 0), ("bad", 1)):
        code, said = go(0, group)
        assert code == end and said.endswith("tier t: did not run: that\n"), (code, said)
    print("tier: self-test passed")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    else:
        sys.exit(run(sys.argv[1], float(sys.argv[2]), sys.argv[3:], ["sh", "scripts/check.sh"]))
