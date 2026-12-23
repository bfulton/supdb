#!/usr/bin/env python3
"""Every figure a document embeds is in the tree.

    python3 scripts/embeds.py [ROOT]
    python3 scripts/embeds.py --list [ROOT]
    python3 scripts/embeds.py --self-test

A markdown file names a figure by a path, `![..](docs/figures/..svg)` or an
`<img src>`, and nothing reads the page but a person: a redraw that drops a
figure leaves a broken image every check walks past. The full rows of the
memory group at `acf1c2a` took two of the README's three figures that way,
out of `docs/figures/full/latest/`. This reads every `.md` git tracks under
ROOT (the repository, by default; every `.md` under it where ROOT is no
repository) and fails where a relative `.svg` one of them names is no file.

`--list` prints the figures the documents name, as paths from ROOT, which
is the set `scripts/figures.sh` commits.

Exit 0 where every one is there, 1 where one is not, 2 where it could not
look.
"""
import os
import re
import subprocess
import sys
import tempfile

NAMED = re.compile(r'(?:\]\(|\bsrc=")([^)"\s]+\.svg)')


def documents(root):
    """The markdown files under root, as paths from it."""
    got = subprocess.run(
        ["git", "-C", root, "ls-files", "-z", "--", "*.md"],
        capture_output=True,
    )
    if got.returncode == 0:
        return sorted(p for p in got.stdout.decode().split("\0") if p)
    found = []
    for at, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if d not in (".git", "target")]
        found += [os.path.relpath(os.path.join(at, f), root) for f in files if f.endswith(".md")]
    return sorted(found)


def missing(root):
    """(document, figure) for each figure a document names that is no file, and the count named."""
    gone, named = [], 0
    for doc in documents(root):
        with open(os.path.join(root, doc), encoding="utf-8", errors="replace") as f:
            text = f.read()
        for fig in sorted(set(NAMED.findall(text))):
            if "://" in fig:
                continue
            named += 1
            if not os.path.isfile(os.path.join(root, os.path.dirname(doc), fig)):
                gone.append((doc, fig))
    return gone, named


def named(root):
    """The figures the documents name, as paths from root."""
    out = set()
    for doc in documents(root):
        with open(os.path.join(root, doc), encoding="utf-8", errors="replace") as f:
            for fig in NAMED.findall(f.read()):
                if "://" not in fig:
                    out.add(os.path.normpath(os.path.join(os.path.dirname(doc), fig)))
    return sorted(out)


def self_test():
    with tempfile.TemporaryDirectory() as root:
        os.makedirs(os.path.join(root, "docs", "figs"))
        os.makedirs(os.path.join(root, "target"))
        with open(os.path.join(root, "README.md"), "w") as f:
            f.write("![here](docs/figs/here.svg)\n![gone](docs/figs/gone.svg)\n"
                    "![far](https://example.com/far.svg)\n")
        with open(os.path.join(root, "docs", "page.md"), "w") as f:
            f.write('<img src="figs/here.svg" alt="here">\n<img alt="gone" src="figs/img-gone.svg">\n')
        with open(os.path.join(root, "target", "built.md"), "w") as f:
            f.write("![no document](nothing.svg)\n")
        open(os.path.join(root, "docs", "figs", "here.svg"), "w").close()
        gone, count = missing(root)
        want = [("README.md", "docs/figs/gone.svg"), (os.path.join("docs", "page.md"), "figs/img-gone.svg")]
        if (gone, count) != (want, 4):
            raise SystemExit(f"embeds self-test: {gone} of {count}, not {want} of 4")
        all_named = [os.path.join("docs", "figs", n) for n in ("gone.svg", "here.svg", "img-gone.svg")]
        if named(root) != all_named:
            raise SystemExit(f"embeds self-test: listed {named(root)}, not {all_named}")
        for name in ("gone.svg", "img-gone.svg"):
            open(os.path.join(root, "docs", "figs", name), "w").close()
        if missing(root) != ([], 4):
            raise SystemExit("embeds self-test: a figure that is there was called missing")
    print("embeds self-test: ok")


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    here = os.path.dirname(os.path.abspath(__file__))
    args = [a for a in sys.argv[1:] if a != "--list"]
    root = args[0] if args else os.path.join(here, "..", "..")
    if not os.path.isdir(root):
        print(f"embeds: {root} is no directory", file=sys.stderr)
        sys.exit(2)
    if "--list" in sys.argv[1:]:
        print("\n".join(named(root)))
        return
    try:
        gone, count = missing(root)
    except OSError as e:
        print(f"embeds: {e}", file=sys.stderr)
        sys.exit(2)
    for doc, fig in gone:
        print(f"embeds: {doc} embeds {fig}, which is not in the tree", file=sys.stderr)
    if gone:
        sys.exit(1)
    if count == 0:
        print("embeds: no document names a figure; the check read nothing", file=sys.stderr)
        sys.exit(2)
    print(f"embeds: the {count} figures the documents embed are in the tree")


if __name__ == "__main__":
    main()
