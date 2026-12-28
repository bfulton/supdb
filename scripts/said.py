"""What a log says of a failure, for a verdict that names the log: a hosted
machine's files go with it, so what they say is printed.

    python3 scripts/said.py LOG [REPORT]
    python3 scripts/said.py --self-test

REPORT is the text a report begins with, a sanitizer's or Miri's. Where the
log has one, the first is printed whole, from its first line to its end, behind
the words of the panics ahead of it, which a fuzzer's report of an abort does
not repeat, and the further ones by their SUMMARY lines. Where it has none, the
tests that failed and each panic's words, the same words in the same place
once, with how many more there were: a test that has threads panic on purpose,
a hundred times over, pushed out the words of the panic that failed it. Where
no test did, the log from its first `error`, and its last lines where it has
none. At most LINES of a log, each cut at WIDTH characters, and set in, so that
no line of a log reads as the verdict's.
"""
import re
import sys
from pathlib import Path

LINES = 120
WIDTH = 300
# The last line of a sanitizer's report, and of Miri's.
END = re.compile(r"^SUMMARY: |^error: aborting due to ")
FAILED = re.compile(r"^test (\S.*) \.\.\. FAILED")
PANIC = re.compile(r"panicked at |^PANIC on |^watchdog: ")
# An error's first line: at its start, or after the test's name, which libtest
# writes with no newline before the test runs on its own thread.
ERROR = re.compile(r"^(test \S.* \.\.\. )?error(\[|:)")
# What stands after a panic's words.
PAST = re.compile(r"^(note: |stack backtrace:|test |---- |failures:|thread ')|^\s*$")


def report_of(lines, report):
    """The first report whole, and the further ones' summaries."""
    starts = [i for i, line in enumerate(lines) if report in line]
    if not starts:
        return []
    ends = [*starts[1:], len(lines)]
    of = []
    for a, b in zip(starts, ends):
        last = next((i for i in range(a, b) if END.search(lines[i])), None)
        of.append((lines[a : b if last is None else last + 1], last is not None))
    first, whole = of[0]
    if len(first) > LINES:
        # Its end kept: the summary names the function.
        cut = len(first) - LINES + (2 if whole else 1)
        tail = first[-1:] if whole else []
        first = [*first[: LINES - 1 - len(tail)], f"... {cut} lines more", *tail]
    if len(of) > 1:
        first = [*first, f"{len(of) - 1} further reports:"]
        first += dict.fromkeys(r[-1] if end else r[0] for r, end in of[1:])
    return first


def failures(lines):
    """The tests that failed, and each panic's words, the same words once."""
    out = [line for line in lines if FAILED.search(line)]
    panics = {}
    for i, line in enumerate(lines):
        if at := PANIC.search(line):
            words = []
            for more in lines[i + 1 : i + 13]:
                if PAST.search(more):
                    break
                words.append(more)
            # Not by the thread's name or number, which each has of its own.
            panics.setdefault((line[at.start() :], *words), []).append([line, *words])
    for same in panics.values():
        out += same[0]
        if len(same) > 1:
            out.append(f"... {len(same) - 1} more of the same words")
    return out


def said(text, report=None):
    """The lines of `text` that say what failed."""
    lines = text.splitlines()
    out = report_of(lines, report) if report else []
    if out:
        ahead = next(i for i, line in enumerate(lines) if report in line)
        out = [*failures(lines[:ahead])[:LINES], *out]
    if not out:
        out = failures(lines)[:LINES]
    if not out:
        at = next((i for i, line in enumerate(lines) if ERROR.search(line)), None)
        out = lines[-LINES // 2 :] if at is None else lines[at : at + LINES]
    return [f"  | {line[:WIDTH]}" for line in out] or ["  | the log is empty"]


def self_test():
    def go(text, report=None):
        return [line[4:] for line in said(text, report)]

    red = "WARNING: ThreadSanitizer: "
    one = f"test a ... {red}data race (pid=1)\n  #0 f\n\n  #1 g\nSUMMARY: race f\n"
    two = f"{red}data race (pid=1)\n  #0 h\nSUMMARY: race h\n"
    assert go("before\n" + one + "after\n", red) == one.splitlines()
    assert go(one + two + two, red) == [*one.splitlines(), "2 further reports:", "SUMMARY: race h"]
    # One cut at the log's end, and one with no end of its own before another.
    assert go(f"{red}x\n  #0 f\n", red) == [f"{red}x", "  #0 f"]
    assert go(f"{red}x\n  #0 f\n{two}", red) == [f"{red}x", "  #0 f", "1 further reports:", "SUMMARY: race h"]
    # A long one keeps its summary.
    long = go(red + "\n" + "  #0 f\n" * 200 + "SUMMARY: race f\n", red)
    assert len(long) == LINES and long[-2:] == ["... 84 lines more", "SUMMARY: race f"], long[-2:]
    assert len(go(red + "\n" + "  #0 f\n" * 200, red)) == LINES
    assert go("error: Undefined Behavior: x\n --> a\nerror: aborting due to 1 previous error\nb\n", "error: Undefined")[-1:] == [
        "error: aborting due to 1 previous error"
    ]
    # The panic a fuzzer's report of an abort comes after.
    fuzz = "thread '<unnamed>' (7) panicked at a.rs:1:2:\nsparse and whole\nnote: run with\n"
    dead = "==7== ERROR: libFuzzer: deadly signal\n    #0 f\nSUMMARY: libFuzzer: deadly signal\n"
    assert go("#1 NEW\n" + fuzz + dead, "ERROR: ") == [*fuzz.splitlines()[:2], *dead.splitlines()]
    # No report: the tests that failed and why.
    panic = "thread 'b' (7) panicked at src/a.rs:1:2:\nassertion failed\n  left: 1\nnote: run with\n"
    fail = f"test a ... ok\ntest b ... FAILED\n---- b stdout ----\n\n{panic}\nfailures:\n    b\n"
    words = ["test b ... FAILED", *panic.splitlines()[:3]]
    assert go(fail) == words and go(fail, red) == words
    assert go("a\nPANIC on the store's thread x: y\n") == ["PANIC on the store's thread x: y"]
    # Panics a test makes on purpose leave room for the one that failed it.
    meant = "".join(f"thread '<unnamed>' ({i}) panicked at t.rs:4:5:\nmeant\n" for i in range(LINES))
    assert go(meant + fail) == [words[0], *meant.splitlines()[:2], f"... {LINES - 1} more of the same words", *words[1:]]
    # A watchdog that ended the run after a test failed.
    hung = "watchdog: c never ended"
    assert go(f"{fail}{hung}\n") == [*words, hung]
    # No test: the build's error, or the log's end.
    assert go("a\nerror[E1]: x\n --> y\n") == ["error[E1]: x", " --> y"]
    stopped = "test a ... error: unsupported operation: x\n --> f\nerror: aborting due to 1 previous error\n"
    assert go("b\n" + stopped, "error: Undefined Behavior: ") == stopped.splitlines()
    assert go("a\n" * 200 + "b\n")[-1] == "b" and len(go("a\n" * 200)) == LINES // 2
    assert go("") == ["the log is empty"]
    assert len(go("x" * 999)[0]) == WIDTH
    print("said: self-test passed")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    else:
        try:
            print("\n".join(said(Path(sys.argv[1]).read_text(errors="replace"), *sys.argv[2:3])))
        except OSError as e:
            print(f"  | no log: {e}")
