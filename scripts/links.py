#!/usr/bin/env python3
"""Every link in the tracked Markdown resolves.

    python3 scripts/links.py          the tree's links
    python3 scripts/links.py --red    the check shown red on known-red inputs

A link is any of these outside a code block or a code span, in any tracked
`.md` file outside the generated ones, its text on one line or several:
`[text](target)`, an image's or one with an image for its text included;
`[name]: target`, and a `[text][name]` is held to such a line; and an HTML
tag's `href`, `src` or `srcset`; and in a Rust file, a full URL alone. A target
with a scheme (`https:`, `mailto:`) is not followed, but this repository's own at
`main` (`HERE`), which is the path behind it. Any other is a path
relative to the file, which must be in the tree, and where it carries a
fragment and names a Markdown file, the fragment must be a heading of that
file as GitHub makes its anchor: lowercased, punctuation dropped, spaces to
hyphens, a repeated heading numbered.

A list whose items a wrap has run into one paragraph, `... an end. - Another`,
is refused as well: a page is read here whole, code left out.

Exit 0 green, 1 where a link does not resolve or a list has run together.
"""
import os
import re
import subprocess
import sys

GENERATED = ("bench/runs/", "docs/figures/")
# This repository's files as a page elsewhere links them.
HERE = "https://github.com/bfulton/supdb/blob/main/"
WHOLE = re.compile(re.escape(HERE) + r"[^\s)>\"`]*")
# A target holds a pair of parentheses, one deep.
LINK = re.compile(r"\]\(\s*(?:<([^>\n]*)>|((?:[^()\s]|\([^()\s]*\))+))")
DEFINED = re.compile(r"^ {0,3}\[([^\]^][^\]]*)\]:\s*<?([^\s>]+)", re.M)
# `a[0][1]` in prose is no link: a link's text follows no word.
NAMED = re.compile(r"(?<![\w\]])\[(?:[^\[\]]|\[[^\[\]]*\](?:\([^()]*\))?)*\]\[([^\]]+)\]")
HTML = re.compile(r"<[a-zA-Z][^<>]*>")
ATTR = re.compile(r"\b(href|src|srcset)\s*=\s*(?:\"([^\"]*)\"|'([^']*)'|([^\s\"'>]+))", re.I)
# Closed by a run of the same mark as long or longer.
FENCE = re.compile(r"^[ \t]*((`|~)\2{2,})(?!\2)[^\n]*\n(?:.*?\n)??[ \t]*\1\2*[ \t]*$", re.M | re.S)
# A span runs over a line's end and not over a blank line.
SPAN = re.compile(r"(?<!`)(`+)(?!`)(?:(?!\n[ \t]*\n).)+?(?<!`)\1(?!`)", re.S)
# An item's dash behind a sentence's end, where only a line's start makes it one.
# What closes the sentence may stand in emphasis, a quote or a bracket.
RUN_ON = re.compile(r"[.?!:][*_\"')]* +-\s+(?=(\S[^\n]{0,40}))")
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


def targets(text):
    """What the links of `text` lead to, and the names its `[text][name]`
    links take that no line defines."""
    text = prose(text)
    defined = DEFINED.findall(text)
    out = [a or b for a, b in LINK.findall(text)] + [t for _, t in defined]
    for tag in HTML.findall(text):
        for attr, *value in ATTR.findall(tag):
            v = "".join(value)
            out += [p.split()[0] for p in v.split(",") if p.strip()] if attr.lower() == "srcset" else [v]
    fold = lambda n: " ".join(n.lower().split())  # noqa: E731
    known = {fold(n) for n, _ in defined}
    return out, [n for n in NAMED.findall(text) if fold(n) not in known]


def broken(name, text, read, exists):
    """A line for each link of `text`, a file at `name`, that does not resolve."""
    found, undefined = targets(text) if name.endswith(".md") else (WHOLE.findall(text), [])
    out = [f"links: {name}: [{n}] is defined by no line of the file" for n in undefined]
    for target in found:
        at = os.path.dirname(name)
        if target.startswith(HERE):
            at, target = "", target[len(HERE):]
        if re.match(r"[a-zA-Z][a-zA-Z0-9+.-]*:", target):
            continue
        path, _, frag = target.partition("#")
        dest = os.path.normpath(os.path.join(at, path)) if path else name
        if dest.startswith(".."):
            out.append(f"links: {name}: ({target}) leaves the tree")
        elif not exists(dest):
            out.append(f"links: {name}: ({target}) names no file of the tree")
        elif frag and dest.endswith(".md") and frag not in anchors(read(dest)):
            out.append(f"links: {name}: ({target}) names no heading of {dest}")
    return out


def run_on(name, text):
    """A line for each item of a list that stands inside a paragraph."""
    return [f"links: {name}: a list's item inside a paragraph: {m!r}" for m in RUN_ON.findall(prose(text))]


def red():
    files = {
        "a/x.md": "# One two\n\n## A `b` c, d!\n\n## Twice\n\n## Twice\n",
        "a/dir/": "",
        "a/two words.md": "",
        "a/a_(b).md": "",
    }
    read = files.__getitem__
    exists = lambda p: p in files or p + "/" in files  # noqa: E731
    cases = [
        ("a file that is there", "[t](x.md)", 0),
        ("a directory that is there", "[t](dir/)", 0),
        ("a heading as GitHub names it", "[t](x.md#a-b-c-d) [u](#one-two)", 0),
        ("a heading repeated", "[t](x.md#twice-1)", 0),
        ("a link with a scheme", "[t](https://example.invalid/x)", 0),
        ("this repository's own by its whole URL", f"[t]({HERE}a/x.md#twice)", 0),
        ("the same, of a file and of a heading that are not there", f"[t]({HERE}gone.md) <a href={HERE}a/x.md#three>", 2),
        ("a link inside code", "`[t](gone.md)`\n\n```\n[t](gone.md)\n```\n", 0),
        ("a file that is not there", "[t](gone.md)", 1),
        ("an image that is not there", "![t](gone.svg)", 1),
        ("a heading that is not there", "[t](x.md#three)", 1),
        ("a heading of this file that is not there", "[t](#three)", 1),
        ("a path out of the tree", "[t](../../x.md)", 1),
        ("a text over two lines", "see [the\nguide](gone.md) and [the\nother](x.md)", 1),
        ("a target on a line of its own", "[t](\ngone.md)", 1),
        ("a target in angle brackets", "[t](<two words.md>) [t](<gone away.md>)", 1),
        ("an image that is a link's text", "[![t](https://example.invalid/x)](gone.md)", 1),
        ("a title after the target", '[t](gone.md "a title") [u](x.md "one")', 1),
        ("a link between two spans over a line's end", "`a\nb` [t](gone.md) `c\nd`", 1),
        ("a link in a span over a line's end", "`a\n[t](gone.md)` ``b ` [t](gone.md)``", 0),
        ("a link past a fence in a list", "- a\n  ```\n  [t](gone.md)\n\n  [t](gone.md)\n  ```\n  [t](gone.md)", 1),
        ("a link between two ticks of two paragraphs", "a ` b\n\n[t](gone.md) ` c", 1),
        ("a fence of four ticks round one of three", "````\n```\n[t](gone.md)\n```\n[t](gone.md)\n````\n[t](gone.md)", 1),
        ("two fences side by side", "```\na\n```\n[t](gone.md)\n```\n[t](gone.md)\n```", 1),
        ("an empty fence", "```\n```\n[t](gone.md)\n```\n```", 1),
        ("a target with parentheses", "[t](a_(b).md) [t](gone_(b).md)", 1),
        ("two indexes in prose", "a[0][1] and [g][y]", 1),
        ("an image that is a named link's text", "[![t](x.md)][y]", 1),
        ("a defined name", "[g][x] [h][ X ]\n\n[x]: x.md", 0),
        ("a defined name whose file is not there", "[g][x]\n\n[x]: gone.md", 1),
        ("a name no line defines", "[g][y]\n\n[x]: x.md", 1),
        ("tags", '<img alt="a" src="x.md"><a href=\'dir/\'>', 0),
        ("tags that lead nowhere", '<img\nsrc="gone.svg"> <a href=gone.md>', 2),
        ("a set of sources", '<source srcset="x.md 1x, dir/ 2x"><img srcset="gone.svg 2x">', 1),
    ]
    for what, text, want in cases:
        files["a/y.md"] = "# One two\n\n" + text
        got = len(broken("a/y.md", files["a/y.md"], read, exists))
        if got != want:
            print(f"links red: {what}: {got} broken, not {want}", file=sys.stderr)
            return 1
    rust = f"//! [t]({HERE}a/x.md) [t]({HERE}gone.md)\n//! [t](gone.md) `a[0][1]`\n"
    if len(broken("a/y.rs", rust, read, exists)) != 1:
        print("links red: a Rust file's full URL to no file", file=sys.stderr)
        return 1
    lists = [
        ("a list", "- One. Two.\n- `three`. Four.\n", 0),
        ("a list run together", "- One. Two. - Three. Four. - `five`. Six.\n", 2),
        ("an item's dash at a line's end", "- One. -\nTwo.\n", 1),
        ("an item behind bold, a quote, a colon and a question", "**A.** - B: - \"C.\" - D? - E\n", 4),
        ("a dash in code, in a sentence and in a sum", "`a. - b` one - two (3 - 4)\n", 0),
        ("a dash behind a bracket", "It is f(x) - 4. Sizes (GB) - as read.\n", 0),
    ]
    for what, text, want in lists:
        got = len(run_on("a/y.md", text))
        if got != want:
            print(f"links red: {what}: {got} found, not {want}", file=sys.stderr)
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

    names = sorted(p for p in tracked if p.endswith((".md", ".rs")) and not p.startswith(GENERATED))
    bad = [line for n in names for line in broken(n, read(n), read, exists)]
    bad += [line for n in names if n.endswith(".md") for line in run_on(n, read(n))]
    for line in bad:
        print(line, file=sys.stderr)
    if not bad:
        print(f"links: ok ({len(names)} files)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
