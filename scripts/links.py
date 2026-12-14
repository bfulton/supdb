#!/usr/bin/env python3
"""Every link in the tracked Markdown resolves.

    python3 scripts/links.py          the tree's links
    python3 scripts/links.py --red    the check shown red on known-red inputs

A link is `[text](target)` or `![text](target)` outside a code block or a
code span, in any tracked `.md` file outside the generated ones. A target
with a scheme (`https:`, `mailto:`) is not followed. Any other is a path
relative to the file, which must be in the tree, and where it carries a
fragment and names a Markdown file, the fragment must be a heading of that
file as GitHub makes its anchor: lowercased, punctuation dropped, spaces to
hyphens, a repeated heading numbered.

Exit 0 green, 1 where a link does not resolve.
"""
import os
import re
import subprocess
import sys

GENERATED = ("bench/runs/", "docs/figures/")
LINK = re.compile(r"!?\[[^\]\n]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
FENCE = re.compile(r"^(```|~~~).*?^\1[^\n]*$", re.M | re.S)
SPAN = re.compile(r"`[^`\n]*`")
HEADING = re.compile(r"^#{1,6}\s+(.*?)\s*#*\s*$", re.M)


def prose(text):
    """`text` with its code blocks and code spans blanked."""
    return SPAN.sub("", FENCE.sub("", text))


def anchors(text):
    """The anchors GitHub gives the headings of `text`."""
    seen, out = {}, set()
    for h in HEADING.findall(FENCE.sub("", text)):
        h = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", h)
        slug = re.sub(r"[^\w\- ]", "", h.replace("`", "").lower()).replace(" ", "-")
        n = seen.get(slug, 0)
        seen[slug] = n + 1
        out.add(slug if n == 0 else f"{slug}-{n}")
    return out


def broken(name, text, read, exists):
    """A line for each link of `text`, a file at `name`, that does not resolve."""
    out = []
    for target in LINK.findall(prose(text)):
        if re.match(r"[a-zA-Z][a-zA-Z0-9+.-]*:", target):
            continue
        path, _, frag = target.partition("#")
        dest = os.path.normpath(os.path.join(os.path.dirname(name), path)) if path else name
        if dest.startswith(".."):
            out.append(f"links: {name}: ({target}) leaves the tree")
        elif not exists(dest):
            out.append(f"links: {name}: ({target}) names no file of the tree")
        elif frag and dest.endswith(".md") and frag not in anchors(read(dest)):
            out.append(f"links: {name}: ({target}) names no heading of {dest}")
    return out


def red():
    files = {
        "a/x.md": "# One two\n\n## A `b` c, d!\n\n## Twice\n\n## Twice\n",
        "a/dir/": "",
    }
    read = files.__getitem__
    exists = lambda p: p in files or p + "/" in files  # noqa: E731
    cases = [
        ("a file that is there", "[t](x.md)", 0),
        ("a directory that is there", "[t](dir/)", 0),
        ("a heading as GitHub names it", "[t](x.md#a-b-c-d) [u](#one-two)", 0),
        ("a heading repeated", "[t](x.md#twice-1)", 0),
        ("a link with a scheme", "[t](https://example.invalid/x)", 0),
        ("a link inside code", "`[t](gone.md)`\n\n```\n[t](gone.md)\n```\n", 0),
        ("a file that is not there", "[t](gone.md)", 1),
        ("an image that is not there", "![t](gone.svg)", 1),
        ("a heading that is not there", "[t](x.md#three)", 1),
        ("a heading of this file that is not there", "[t](#three)", 1),
        ("a path out of the tree", "[t](../../x.md)", 1),
    ]
    for what, text, want in cases:
        files["a/y.md"] = "# One two\n\n" + text
        got = len(broken("a/y.md", files["a/y.md"], read, exists))
        if got != want:
            print(f"links red: {what}: {got} broken, not {want}", file=sys.stderr)
            return 1
    print("links red: ok")
    return 0


def main():
    if sys.argv[1:] == ["--red"]:
        return red()
    ls = subprocess.run(("git", "ls-files", "-z"), capture_output=True, text=True, check=True)
    tracked = set(filter(None, ls.stdout.split("\0")))
    dirs = {os.path.dirname(p) for p in tracked}
    dirs |= {d[: i] for d in dirs for i, c in enumerate(d) if c == "/"}

    def read(p):
        with open(p, encoding="utf-8") as f:
            return f.read()

    def exists(p):
        return p in tracked or p.rstrip("/") in dirs or p == "."

    names = sorted(p for p in tracked if p.endswith(".md") and not p.startswith(GENERATED))
    bad = [line for n in names for line in broken(n, read(n), read, exists)]
    for line in bad:
        print(line, file=sys.stderr)
    if not bad:
        print(f"links: ok ({len(names)} files)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
