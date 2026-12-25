#!/usr/bin/env python3
"""Everything the tree cites at a commit is in that commit's tree.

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

A tracked Markdown file cites more: any path in backticks that `at` and a
commit follow at once, and a command, which is spans in backticks with the
commit it ran at after them in the same paragraph. The commit is held to the
same, the path to its tree, every arm a command names to the suite's roster
in that tree (`bench/src/engines.rs`), and every side of a pairing that stands
for one (`A B`, `BASE,HEAD`, `supdb,ARM`) to an arm named in backticks behind its
own letter or word after the command, before the commit, or to a list the
command is run "over"; and every script and every example it
runs to a file of it. Every other commit in backticks, on its own, is held to
being one that is reached.
`pair.sh` is let off before the commit that brought it (`PAIR_SINCE`): the
documents say to run today's over that commit's `bench`. An `ARM` outside such a
list is each arm in turn, and a script given without its arguments names no
side: both are the text's to tell. A command with no commit after it in its
paragraph cites nothing, and the last line says how many there are.

Exit 0 green; 1 where a citation carries no commit, names a commit nothing
reaches, or names a path, an arm or a script its commit does not hold; 2
where the check did not run, because this clone holds no pull request ref to
read a commit by.
"""
import contextlib
import functools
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
# In Markdown: a path at a commit, and what a command's spans are read for.
PATH_AT = re.compile(r"`([\w.-]+(?:/[\w.-]+)+/?)`,? at `([0-9a-f]{7,40})`")
SPAN = re.compile(r"`([^`]+)`")
COMMIT = re.compile(r"[0-9a-f]{7,40}")
# A commit that stands alone: of the lengths the documents write one at, with
# a digit and a letter, since a word may be spelled in the letters and a count
# in the digits.
ALONE = re.compile(r"`((?=[a-f]*[0-9])(?=[0-9]*[a-f])(?:[0-9a-f]{7,12}|[0-9a-f]{40}))`")
ARM = re.compile(r"(?<![\w./-])(?:supdb|lmdb|rocksdb|faster)(?:-[a-z0-9]+)+(?![\w./-])")
EXAMPLE = re.compile(r"--example[ =]([\w-]+)")
# The arms with no hyphen, which are words of the prose but in a span alone.
BARE = ("supdb", "lmdb", "rocksdb", "faster")
# A side of a pairing that stands for an arm named after the command. An `ARM`
# alone is each arm in turn, which the text about it tells.
STANDS = re.compile(r"(?<![\w./-])(?:[AB](?=[ ,])|(?:ARM|BASE|HEAD)(?=,))|(?<=,)(?:[AB]|ARM|BASE|HEAD)\b")
SCRIPT = re.compile(r"(?<![\w./-])((?:[\w-]+/)*[\w-]+\.(?:sh|py))(?![\w/])")
PAIR_SINCE = "00c5af0b"
ROSTER = "bench/src/engines.rs"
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


def unnamed(sides, rest):
    """The `sides` of a command that `rest`, what stands between it and its
    commit, names no arm for."""
    arm = r"`(?:%s)(?:-[a-z0-9]+)*`" % "|".join(BARE)
    over = re.search(rf"\bover ({arm}(?:(?:, and |, | and ){arm})*)", rest)
    if over and len(re.findall(arm, over.group(1))) >= max(2, len(sides)):
        return []
    return [s for s in sides if not re.search(rf"\b{s}\b[^`.;]{{0,30}}{arm}", rest)]


def commands(name, text):
    """(file, thing, commit) for what a Markdown file's paragraphs cite at a
    commit: a path as `citations` gives it, an arm as `arm NAME`, a script as
    `script NAME` and an example as the script `examples/NAME.rs`; a side of a
    pairing that no arm is named for as `arm A`, which no suite has. What stands
    after a paragraph's last commit, or in a paragraph with none, is of the tree
    as it is and cites nothing: a script or an example there is a thing with the
    commit "", for the count of them."""
    out = []
    for para in re.split(r"\n\s*\n", re.sub(r"^```[\s\S]*?^```", "", text, flags=re.M)):
        flat = re.sub(r"\s+", " ", para)
        # A note of the two directories is `citations`' to read.
        out += [(name, *m.groups()) for m in PATH_AT.finditer(flat) if not m.group(1).startswith(DIRS)]
        waiting, stands = [], []
        for m in SPAN.finditer(flat):
            span = m.group(1)
            if COMMIT.fullmatch(span) and flat[: m.start()].endswith((" at ", "(at ")):
                # Each side a command leaves to the text has an arm of its own
                # after it, or is an arm the suite never had.
                for sides, end in stands:
                    waiting += ["arm " + side for side in unnamed(sides, flat[end : m.start()])]
                out += [(name, w, span) for w in waiting if w]
                waiting, stands = [], []
                continue
            # An arm in a span of its own is a command's where a command
            # stands before it ("A each of `...`"), and a mention otherwise.
            if " " in span:
                waiting += ["script " + x for x in SCRIPT.findall(span)] + [""]
                waiting += [f"script examples/{x}.rs" for x in EXAMPLE.findall(span)]
            if waiting:
                waiting += ["arm " + a for a in ARM.findall(span)]
                if " " in span:
                    stands.append((list(dict.fromkeys(STANDS.findall(span))), m.end()))
        out += [(name, w, "") for w in waiting if w.startswith("script ")]
    return out


def alone(name, text):
    """(file, None, commit) for each commit a Markdown file names in
    backticks, wherever it stands."""
    text = re.sub(r"^```[\s\S]*?^```", "", text, flags=re.M)
    return [(name, None, c) for c in ALONE.findall(text)]


@functools.lru_cache(None)
def roster(commit):
    return git("show", f"{commit}:{ROSTER}").stdout


@functools.lru_cache(None)
def files(commit):
    names = git("ls-tree", "-r", "--name-only", commit).stdout.split("\n")
    return {"/".join(n.split("/")[i:]) for n in names for i in range(n.count("/") + 1)}


@functools.lru_cache(None)
def reached(commit, refs):
    """Why `commit` cannot be read, or None."""
    if git("cat-file", "-e", commit + "^{commit}").returncode != 0:
        return f"names {commit}, which is no commit here"
    if not git("for-each-ref", "--count=1", "--contains", commit, *refs).stdout.strip():
        return f"names {commit}, which no pull request's ref and no main reaches"
    return None


@functools.lru_cache(None)
def holds(commit, thing):
    """Why `commit`'s tree does not hold `thing`, or None."""
    kind, _, what = thing.rpartition(" ")
    if kind == "arm":
        if f'"{what}"' in roster(commit):
            return None
        return f"is no arm of {commit}'s suite"
    if kind == "script":
        if what.endswith("pair.sh") and git("merge-base", "--is-ancestor", PAIR_SINCE, commit).returncode:
            return None
        if what in files(commit):
            return None
    elif git("cat-file", "-e", f"{commit}:{what.rstrip('/')}").returncode == 0:
        return None
    return f"is missing from {commit}'s tree"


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
        if name.endswith(".md"):
            out += commands(name, text) + alone(name, text)
    return out


def check(cites, refs=("refs/remotes/pull", "refs/remotes/origin/main")):
    """The exit code for `cites`, with a line for each that is not green."""
    if not git("for-each-ref", "--count=1", refs[0]).stdout.strip():
        print(f"cited: did not run: no ref under {refs[0]}: {FETCH}", file=sys.stderr)
        return 2
    bad = 0
    for name, path, commit in cites:
        why = None
        if commit == "":
            continue
        if commit is None:
            why = "carries no commit (`PATH` at `COMMIT`, in one sentence)"
        else:
            why = reached(commit, tuple(refs)) or (path and holds(commit, path))
        if why:
            bad += 1
            print(f"cited: {name}: {path or 'a commit'} {why}", file=sys.stderr)
    return 1 if bad else 0


def red():
    """The check refuses what it must, and passes what it should."""
    # A commit some ref here reaches, whatever is checked out: the newest that
    # touched the suite's roster, whose tree holds what the green cases cite.
    space = "refs/remotes"
    head = git("rev-list", "-1", "--remotes", "--", ROSTER).stdout.strip()
    if not head:
        print(f"cited red: did not run: no ref under {space}", file=sys.stderr)
        return 2
    d = DIRS[0]
    # What the green cases cite is drawn from that commit's own tree: it may
    # be an open request's, which names its arms and its files as it likes.
    tree = git("ls-tree", "-r", "--name-only", head).stdout.split("\n")
    arm = next(iter(re.findall(r'"(supdb-[a-z0-9]+)"', roster(head))), None)
    doc = next((f for f in tree if re.fullmatch(r"docs/[\w-]+\.md", f)), None)
    example = next((m[1] for f in tree if (m := re.fullmatch(r"examples/([\w-]+)\.rs", f))), None)
    if not (arm and doc and example):
        print(f"cited red: did not run: {head} has no arm, document or example to cite", file=sys.stderr)
        return 2
    # A hosted runner names no one to commit as.
    who = ("-c", "user.name=cited.py", "-c", "user.email=cited@localhost")
    orphan = git(*who, "commit-tree", head + "^{tree}", "-m", "cited.py red").stdout.strip()
    if not orphan:
        print("cited red: did not run: git made no commit for no ref to reach", file=sys.stderr)
        return 2
    cases = [
        ("a path its commit holds", f"(`README.md` and `{d}/x.md`)", None, 0, [("t", "README.md", head)]),
        ("a path its commit does not hold", f"`{d}/no-such-note.md` at `{head}`", 1, 1, None),
        ("a citation with no commit", f"`{d}/note.md`, as measured", 1, 1, None),
        ("a missing path cut by a line's end", f"`{d}/\n  note.md` at `{head}`", 1, 1, None),
        ("a commit that is no object", f"`{d}/note.md` at `{'0' * 39}1`", 1, 1, None),
        ("a commit no ref reaches", f"`{d}/note.md` at `{orphan}`", 1, 1, None),
        ("a file of the tree its commit does not hold", f"`docs/no-such.md` at `{head}`", 1, 1, None),
        ("a file of the tree its commit holds", f"`{doc}` at `{head}`", 1, 0, None),
        ("an arm of the suite", f"`pair.sh {arm} lmdb 1` at `{head}`", 2, 0, None),
        ("an arm the suite never had", f"`bench ab --arms supdb,supdb-nosuch`, at `{head}`", 1, 1, None),
        ("an arm named after its command", f"`pair.sh A lmdb 1`, A `supdb-nosuch`, at `{head}`", 2, 1, None),
        ("an arm that is named nowhere", f"`bench ab --arms {arm},ARM --size 1`, at `{head}`", 2, 1, None),
        ("each arm in turn", f"`point_ops ARM 1` of `pair.sh`, at `{head}`", 0, 0, None),
        ("two arms that are named nowhere", f"`pair.sh A B 1`, at `{head}`", 3, 1, None),
        ("one arm of two that is named nowhere", f"`pair.sh A B 1`, B `{arm}`, at `{head}`", 3, 1, None),
        ("two arms named, one by a word", f"`pair.sh A B 1`, A `{arm}` and B `lmdb`, at `{head}`", 2, 0, None),
        ("a side named, and an arm that is no side", f"`pair.sh A B 1`, A `{arm}`, against the reads of `lmdb`, at `{head}`", 3, 1, None),
        ("two commands of a side each, one named", f"`pair.sh A lmdb 1` and `pair.sh B lmdb 2`, A `{arm}`, at `{head}`", 4, 1, None),
        ("a list of arms, each a side in turn", f"`pair.sh A B 1`, over `{arm}`, `supdb` and `lmdb`, at `{head}`", 2, 0, None),
        ("a side by another name", f"`bench ab --arms BASE,HEAD --size 1`, at `{head}`", 2, 1, None),
        ("an arm that stands first", f"`bench ab --arms ARM,supdb --size 1`, at `{head}`", 1, 1, None),
        ("two commits that are no arms", f"`alternate.py run BASE HEAD OUT`, at `{head}`", 1, 0, None),
        ("arms named after their command", f"`pair.sh A lmdb 1`, A `{arm}`, at `{head}`", 2, 0, None),
        ("an arm no command stands before", f"`supdb-nosuch` came at `{head}`", 0, 0, None),
        ("a script its commit does not hold", f"`python3 scripts/nosuch.py x` at `{head}`", 1, 1, None),
        ("an example its commit does not hold", f"`cargo run --example nosuch -- 1`, at `{head}`", 1, 1, None),
        ("an example of the tree", f"`cargo run --release --example {example} -- x`, at `{head}`", 1, 0, None),
        ("a command of the paragraph before", f"`bench ab --arms supdb-nosuch`\n\nThen, at `{head}`", 0, 0, None),
        ("a script with no commit, which is counted", f"`pair.sh {arm} lmdb 1`", 1, 0, None),
        ("a file at a commit no ref reaches", f"`{doc}` at `{orphan}`", 1, 1, None),
        ("two commands, each at its own commit", f"`pair.sh {arm} lmdb 1` at `{head}`, `pair.sh faster lmdb 1` at `{head}`", 3, 0, None),
        ("a commit alone that is no object", "", None, 1, alone("t", f"a trial (`{'0' * 39}a`)")),
        ("a commit alone that no ref reaches", "", None, 1, alone("t", f"a trial (`{orphan}`)")),
        ("a commit alone that a ref reaches", "", None, 0, alone("t", f"a trial (`{head}`)")),
        ("a hash and a count, which are no commits", "", None, 0, alone("t", "`4e0db7c9257f9220`, `3000000`")),
        ("the directories named bare", f"notes under `{d}/` and `{DIRS[1]}/`", 0, 0, None),
    ]
    for what, text, found, want, cites in cases:
        got_cites = citations("red", text) + commands("red.md", text)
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
    over = sum(1 for _, _, commit in cites if commit == "")
    cites = [c for c in cites if c[2] != ""]
    if code == 0:
        print(f"cited: ok ({len(cites)} citations, {len({(p, c) for _, p, c in cites})} distinct; {over} commands name no commit)")
    return code


if __name__ == "__main__":
    sys.exit(main())
