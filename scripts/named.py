#!/usr/bin/env python3
"""The glossary and the design name what the source holds.

    python3 scripts/named.py          the two documents
    python3 scripts/named.py --red    the check shown red on known-red inputs

`docs/glossary.md` defines each word at an item of the source, by the
item's name, and `docs/design.md` describes the tree by its names. A name
that is renamed or removed turns this red. Every code span of the two is
held to one of:

- a path of the tree, a file or a directory, which a span with a slash or a
  source file's extension in it, no space or placeholder, and no leading
  slash must be;
- an item path (`A::B`): each segment is defined in the Rust source, and a
  segment after a module's name in that module's file, after a type's name
  in a file that defines the type. A leading `supdb::` is the crate;
- one identifier with a capital or an underscore in it: a whole word of the
  tracked source;
- anything else (a file's name, a command, an expression): each stretch of
  it between placeholders (`<n>`, `*`, `…`) is text of the tracked source.

The tracked source is every tracked file but the Markdown and the generated
rows and figures. `docs/design.md` is also held to its length, WORDS at
most, and its table "The source by file" to naming each file under `src/`
once and no file that is gone.

`docs/encryption.md` says under "What a change to the directory does" which
test holds each line of its list. Each line names one at least, and each test
it names is a test of a file the words above the list name.

Exit 0 green, 1 red.
"""
import os
import re
import subprocess
import sys

DOCS = ("docs/glossary.md", "docs/design.md")
DESIGN = "docs/design.md"
ENCRYPTION = "docs/encryption.md"
WORDS = 6500
GENERATED = ("bench/runs/", "docs/figures/")
FENCE = re.compile(r"^(```|~~~).*?^\1[^\n]*$", re.M | re.S)
COMMENT = re.compile(r"<!--.*?-->", re.S)
SPAN = re.compile(r"`([^`\n]+)`")
IDENT = r"[A-Za-z_][A-Za-z0-9_]*"
ITEM = re.compile(rf"^{IDENT}(::{IDENT})+(\(\))?$")
ONE = re.compile(rf"^{IDENT}(\(\))?$")
HOLE = re.compile(r"<[^>]*>|\*|…|\.\.\.")
HELD = "What a change to the directory does"
TEST = re.compile(r"#\[test\]\n(?:\s*(?:#\[|//)[^\n]*\n)*\s*fn (\w+)\(")
TESTLIKE = re.compile(r"^[a-z0-9]+(_[a-z0-9]+){2,}$")
PATHLIKE = re.compile(r"^[\w./-]*(/|\.(rs|md|sh|py|txt|toml|yml|mjs|json))[\w./-]*$")


def lines_with(name, text):
    """The lines of `text` that hold `name`, which are the ones a pattern
    of it is searched for in: over a whole file it tries every line."""
    out, at = [], text.find(name)
    while at >= 0:
        end = text.find("\n", at)
        end = len(text) if end < 0 else end
        out.append(text[text.rfind("\n", 0, at) + 1:end])
        at = text.find(name, end)
    return "\n".join(out)


class Source:
    """The tracked source: its paths, its text, and the Rust under it."""

    def __init__(self, files, others=()):
        self.files = files
        self.paths = set(files) | set(others)
        for p in list(self.paths):
            while "/" in p:
                p = p.rsplit("/", 1)[0]
                self.paths.add(p)
        self.text = "\n".join(files.values())
        self.rust = {p: t for p, t in files.items() if p.endswith(".rs")}

    def defines(self, name, text):
        n = re.escape(name)
        return re.search(
            rf"\b(?:fn|struct|enum|trait|const|static|type|mod|union)\s+{n}\b"
            rf"|^\s*(?:pub(?:\([^)]*\))?\s+)?{n}\s*:"
            + (rf"|^\s*{n}\s*(?:,|\(|\{{|=|$)" if name[:1].isupper() else ""),
            lines_with(name, text),
            re.M,
        )

    def module(self, name):
        """The files of the module `name`, where it is one."""
        return [p for p in self.rust if p.endswith(f"/{name}.rs") or p.endswith(f"/{name}/mod.rs")]

    def item(self, span):
        """Why the item path `span` is not in the source, or None."""
        segs = span.removesuffix("()").split("::")
        if segs[0] in ("supdb", "crate"):
            segs = segs[1:]
        scope = list(self.rust)
        for i, seg in enumerate(segs):
            here = [p for p in scope if self.defines(seg, self.rust[p])]
            impls = re.compile(rf"^impl\b[^{{;\n]*\b{re.escape(seg)}\b", re.M)
            mods = self.module(seg)
            if not here and not (i == 0 and mods):
                where = "the Rust source" if i == 0 else f"a file that defines `{segs[i - 1]}` or has an impl of it"
                return f"`{seg}` is defined in no file of {where}"
            # What follows a module is in its file; what follows a type is
            # in a file that defines the type or has an impl of it.
            scope = mods if mods else [p for p in self.rust if p in here or impls.search(lines_with(seg, self.rust[p]))]
        return None

    def holds(self, span):
        """Why `span` names nothing of the source, or None."""
        if span.rstrip("/") in self.paths:
            return None
        if PATHLIKE.match(span) and not span.startswith("/"):
            return "is no path of the tree"
        if ITEM.match(span):
            return self.item(span)
        if ONE.match(span) and re.search(r"[A-Z_]", span):
            word = span.removesuffix("()")
            if re.search(rf"(?<![A-Za-z0-9_]){re.escape(word)}(?![A-Za-z0-9_])", self.text):
                return None
            return "is no word of the tracked source"
        for part in HOLE.split(span):
            part = part.strip()
            if len(part) >= 2 and part not in self.text:
                return f"`{part}` is no text of the tracked source"
        return None


def prose(text):
    return FENCE.sub("", COMMENT.sub("", text))


def spans(text):
    return SPAN.findall(prose(text))


def check_names(name, text, src):
    out = []
    for span in dict.fromkeys(spans(text)):
        why = src.holds(span)
        if why:
            out.append(f"named: {name}: `{span}`: {why}")
    return out


def check_table(name, text, src):
    """The design's table of the source names each file under src/ once, one
    file or several of one part to a row, but for the engine's tests
    (`src/db/tests/`), which are the tests of what is in it."""
    m = re.search(r"^## The source by file\n(.*?)(?=^## |\Z)", text, re.M | re.S)
    if not m:
        return [f"named: {name}: no section \"The source by file\""]
    cells = re.findall(r"^\| (`src/[^|]+`) \|", m.group(1), re.M)
    rows = [p for cell in cells for p in re.findall(r"`(src/[^`]+)`", cell)]
    want = sorted(p for p in src.files
                  if p.startswith("src/") and p.endswith(".rs") and not p.startswith("src/db/tests/"))
    out = [f"named: {name}: the table names `{p}` {rows.count(p)} times" for p in sorted(set(rows)) if rows.count(p) > 1]
    out += [f"named: {name}: the table names `{p}`, which is no file under src/" for p in sorted(set(rows) - set(want))]
    out += [f"named: {name}: the table does not name `{p}`" for p in sorted(set(want) - set(rows))]
    return out


def check_length(name, text):
    n = len(re.findall(r"\S+", prose(text)))
    return n, ([f"named: {name}: {n} words, past {WORDS}"] if n > WORDS else [])


def check_held(name, text, src):
    """Each line of the list under HELD names a test, and one of a file the
    words above the list name: a path, or a module of the source."""
    m = re.search(rf"^#+ {HELD}\n(.*?)(?=^#|\Z)", text, re.M | re.S)
    head, *lines = re.split(r"^- ", m.group(1), flags=re.M) if m else [""]
    if not lines:
        return [f"named: {name}: no list under \"{HELD}\""]
    files = [p for s in SPAN.findall(head) for p in ([s] if s in src.rust else src.module(s))]
    tests = {t for p in files for t in TEST.findall(src.rust[p])}
    out = []
    for line in lines:
        said = [s for s in SPAN.findall(line) if TESTLIKE.match(s)]
        what = " ".join(line.split())[:60]
        if not said:
            out.append(f"named: {name}: no test holds \"{what}\"")
        out += [f"named: {name}: `{s}` is no test of {', '.join(files)}" for s in said if s not in tests]
    return out


def tracked_source():
    ls = subprocess.run(("git", "ls-files", "-z"), capture_output=True, text=True, check=True)
    files, others = {}, []
    for p in filter(None, ls.stdout.split("\0")):
        if p.endswith(".md") or p.startswith(GENERATED):
            others.append(p)
            continue
        try:
            with open(p, encoding="utf-8") as f:
                files[p] = f.read()
        except (UnicodeDecodeError, FileNotFoundError, IsADirectoryError):
            files[p] = ""
    return Source(files, others)


def red():
    src = Source(
        {
            "src/lib.rs": "pub mod alpha;\npub struct Outer {\n    pub field: u32,\n}\n",
            "src/alpha.rs": "pub struct Inner;\nimpl Inner {\n    pub fn go(&self) {}\n}\npub const LIMIT_BYTES: usize = 1;\n"
            "pub enum Kind {\n    First,\n    Second(u8),\n}\n",
            "bench/gamma.rs": "impl Inner {\n    fn far(&self) {}\n}\n",
            "scripts/run.sh": "ls seg-1.sup\nexport ALPHA_SWITCH=1\n",
        }
    )
    green = ["src/alpha.rs", "src", "Outer::field", "alpha::Inner", "Inner::go", "Inner::far", "supdb::alpha::Kind", "Kind::Second",
             "LIMIT_BYTES", "ALPHA_SWITCH", "Inner", "seg-<n>.sup", "ls seg-1.sup"]
    refused = ["alpha.rs", "Outer::far", "lib/alpha.rs", "src/beta.rs", "Outer::gone", "alpha::Outer", "Inner::field", "Gone", "LIMIT_BITS", "par-<n>.sup",
               "beta::Inner", "Kind::Third"]
    for span in green:
        if src.holds(span):
            print(f"named red: `{span}` refused: {src.holds(span)}", file=sys.stderr)
            return 1
    for span in refused:
        if not src.holds(span):
            print(f"named red: `{span}` let through", file=sys.stderr)
            return 1
    table = "## The source by file\n\n| file | what |\n|---|---|\n| `src/lib.rs` | a |\n"
    cases = [
        ("a file under src/ the table leaves out", table, 1),
        ("a table of every file", table + "| `src/alpha.rs` | b |\n", 0),
        ("two files in a row", "## The source by file\n\n| file | what |\n|---|---|\n| `src/lib.rs`, `src/alpha.rs` | a |\n", 0),
        ("a file named twice", table + "| `src/alpha.rs` | b |\n| `src/alpha.rs` | c |\n", 1),
        ("a file that is gone", table + "| `src/alpha.rs` | b |\n| `src/beta.rs` | c |\n", 1),
        ("no table", "## Another section\n", 1),
    ]
    for what, text, want in cases:
        got = len(check_table("red", text, src))
        if got != want:
            print(f"named red: {what}: {got} lines, not {want}", file=sys.stderr)
            return 1
    held = f"#### {HELD}\n\nEach held by a test (`src/lib.rs`, or `alpha`'s own):\n\n"
    tests = Source({"src/lib.rs": "#[test]\nfn it_is_so() {}\nfn it_is_not_one() {}\n",
                    "src/alpha.rs": "#[test]\n#[cfg(unix)]\nfn that_is_so() {}\n",
                    "src/beta.rs": "#[test]\nfn it_is_elsewhere() {}\n"})
    cases = [
        ("each line held", held + "- one (`it_is_so`);\n- two\n  (`that_is_so`).\n", 0),
        ("a line that names no test", held + "- one (`it_is_so`);\n- `two`.\n", 1),
        ("a test of a file the words do not name", held + "- one (`it_is_elsewhere`).\n", 1),
        ("a function that is no test", held + "- one (`it_is_not_one`).\n", 1),
        ("a test that is gone beside one that is not", held + "- one (`it_is_so`, `it_was_so_once`).\n", 1),
        ("no list", held, 1),
        ("no section", "#### Another\n\n- one (`it_is_so`)\n", 1),
    ]
    for what, text, want in cases:
        got = len(check_held("red", text, tests))
        if got != want:
            print(f"named red: {what}: {got} lines, not {want}", file=sys.stderr)
            return 1
    if check_length("red", "word " * WORDS)[1] or not check_length("red", "word " * (WORDS + 1))[1]:
        print("named red: the length is not held at WORDS", file=sys.stderr)
        return 1
    if spans("`a` <!-- `b` -->\n```\n`c`\n```\n") != ["a"]:
        print("named red: a span inside a comment or a code block is read", file=sys.stderr)
        return 1
    print("named red: ok")
    return 0


def main():
    if sys.argv[1:] == ["--red"]:
        return red()
    src = tracked_source()
    bad, count = [], 0
    for name in DOCS:
        if not os.path.exists(name):
            bad.append(f"named: {name} is not there")
            continue
        with open(name, encoding="utf-8") as f:
            text = f.read()
        count += len(set(spans(text)))
        bad += check_names(name, text, src)
        if name == DESIGN:
            words, over = check_length(name, text)
            bad += over + check_table(name, text, src)
    if os.path.exists(ENCRYPTION):
        with open(ENCRYPTION, encoding="utf-8") as f:
            bad += check_held(ENCRYPTION, f.read(), src)
    else:
        bad.append(f"named: {ENCRYPTION} is not there")
    for line in bad:
        print(line, file=sys.stderr)
    if not bad:
        print(f"named: ok ({count} names; {DESIGN} is {words} words)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
