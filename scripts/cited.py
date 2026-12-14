#!/usr/bin/env python3
"""Every note the tree cites is where the citation says.

    python3 scripts/cited.py          the tree's citations
    python3 scripts/cited.py --red    the check shown red on known-red inputs

The working notes of the passes (`release/findings/`, `scratch/`) are in no
tree of main: a note is cited as its path at a commit, and the commit is in
its pull request's history, which a clone reaches with

    git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'

A citation is a path under either directory, in any tracked file outside the
generated ones, followed within the same sentence by "at" and a commit in
backticks. Each is held to three things: the commit is an object here, a
pull request's ref or origin/main reaches it, and the path is in its tree.
The two directories named bare, with nothing after the slash, are prose.

Exit 0 green; 1 where a citation carries no commit, names a commit nothing
reaches, or names a path its commit does not hold; 2 where the check did not
run, because this clone holds no pull request ref to read a commit by.
"""
import contextlib
import io
import re
import subprocess
import sys

DIRS = ("release/findings", "scratch")
GENERATED = ("bench/runs/", "docs/figures/")
PATH = re.compile(r"(?<![\w./-])(?:%s)/[\w./-]*" % "|".join(map(re.escape, DIRS)))
AT = re.compile(r"\bat `([0-9a-f]{7,40})`")
LEADER = re.compile(r"^\s*(?://[/!]?|#)\s?", re.M)
# How far past a path its commit may stand: a sentence's length.
REACH = 200
FETCH = "git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'"


def git(*args):
    return subprocess.run(("git",) + args, capture_output=True, text=True)


def citations(name, text):
    """(file, path, commit or None) for each citation in `text`."""
    flat = re.sub(r"\s+", " ", LEADER.sub("", text))
    # A path in backticks that a line's end cut after a slash is the path.
    flat = re.sub(r"(`[^` ]*/) (?=[\w.-])", r"\1", flat)
    out = []
    for m in PATH.finditer(flat):
        path = m.group(0).rstrip(".")
        if path.rstrip("/") in DIRS:
            continue
        at = AT.search(flat, m.end(), m.end() + REACH)
        out.append((name, path, at.group(1) if at else None))
    return out


def tree_citations():
    names = git("ls-files", "-z").stdout.split("\0")
    out = []
    for name in names:
        if not name or name.startswith(GENERATED) or name == "scripts/cited.py":
            continue
        try:
            with open(name, encoding="utf-8") as f:
                text = f.read()
        except (UnicodeDecodeError, FileNotFoundError, IsADirectoryError):
            continue
        out += citations(name, text)
    return out


def check(cites, refs=("refs/remotes/pull", "refs/remotes/origin/main")):
    """The exit code for `cites`, with a line for each that is not green."""
    if not git("for-each-ref", "--count=1", refs[0]).stdout.strip():
        print(f"cited: did not run: no ref under {refs[0]}: {FETCH}", file=sys.stderr)
        return 2
    bad = 0
    for name, path, commit in cites:
        why = None
        if commit is None:
            why = "carries no commit (`PATH` at `COMMIT`, in one sentence)"
        elif git("cat-file", "-e", commit + "^{commit}").returncode != 0:
            why = f"names {commit}, which is no commit here"
        elif not git("for-each-ref", "--count=1", "--contains", commit, *refs).stdout.strip():
            why = f"names {commit}, which no pull request's ref and no main reaches"
        elif git("cat-file", "-e", f"{commit}:{path.rstrip('/')}").returncode != 0:
            why = f"is missing from {commit}'s tree"
        if why:
            bad += 1
            print(f"cited: {name}: {path} {why}", file=sys.stderr)
    return 1 if bad else 0


def red():
    """The check refuses what it must, and passes what it should."""
    # A commit some ref here reaches, whatever is checked out: a ref's own tip.
    space = "refs/remotes"
    head = git("for-each-ref", "--count=1", "--format=%(objectname)", space).stdout.strip()
    if not head:
        print(f"cited red: did not run: no ref under {space}", file=sys.stderr)
        return 2
    d = DIRS[0]
    orphan = git("commit-tree", head + "^{tree}", "-m", "cited.py red").stdout.strip()
    cases = [
        ("a path its commit holds", f"(`README.md` and `{d}/x.md`)", None, 0, [("t", "README.md", head)]),
        ("a path its commit does not hold", f"`{d}/no-such-note.md` at `{head}`", 1, 1, None),
        ("a citation with no commit", f"`{d}/note.md`, as measured", 1, 1, None),
        ("a missing path cut by a line's end", f"`{d}/\n  note.md` at `{head}`", 1, 1, None),
        ("a commit that is no object", f"`{d}/note.md` at `{'0' * 39}1`", 1, 1, None),
        ("a commit no ref reaches", f"`{d}/note.md` at `{orphan}`", 1, 1, None),
        ("the directories named bare", f"notes under `{d}/` and `{DIRS[1]}/`", 0, 0, None),
    ]
    for what, text, found, want, cites in cases:
        got_cites = citations("red", text)
        if found is not None and len(got_cites) != found:
            print(f"cited red: {what}: read as {len(got_cites)} citations, not {found}", file=sys.stderr)
            return 1
        with contextlib.redirect_stderr(io.StringIO()):
            got = check(cites if cites is not None else got_cites, refs=(space,))
        if got != want:
            print(f"cited red: {what}: the check exited {got}, not {want}", file=sys.stderr)
            return 1
    with contextlib.redirect_stderr(io.StringIO()):
        got = check([("red", "README.md", head)], refs=("refs/no-such-namespace",))
    if got != 2:
        print(f"cited red: no ref to read by: the check exited {got}, not 2", file=sys.stderr)
        return 1
    print("cited red: ok")
    return 0


def main():
    if sys.argv[1:] == ["--red"]:
        return red()
    cites = tree_citations()
    code = check(cites)
    if code == 0:
        print(f"cited: ok ({len(cites)} citations, {len({(p, c) for _, p, c in cites})} distinct)")
    return code


if __name__ == "__main__":
    sys.exit(main())
