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
  in a file that defines the type. A leading `supdb::` is the crate. The
  last segment is not public behind the `testing` feature alone, which the
  crate as shipped does not have;
- one identifier with a capital or an underscore in it: a whole word of the
  tracked source;
- anything else (a file's name, a command, an expression): each stretch of
  it between placeholders (`<n>`, `*`, `…`) is text of the tracked source.

The tracked source is every tracked file but the Markdown and the generated
rows and figures. `docs/design.md` is also held to its length, WORDS at
most, and its table "The source by file" to naming each file under `src/`
once and no file that is gone.

`docs/encryption.md` says under "What a change to the directory does" which
test holds each row of its table. Each row names one at least, and each test
it names is a test of a file the words above the table name.

Two more are held to what they repeat: `CITATION.cff` to the newest release
`CHANGELOG.md` dates and to the licence and repository of `Cargo.toml`, and
`THIRD-PARTY.md` to naming every crate a tracked manifest depends on.

`docs/measurements.md` names options the suite's arms set. Those of them that
are public behind the `testing` feature alone are the ones its bullet "An arm
may set an option that a program cannot" lists, no more and no fewer.

`README.md` says that the losses chosen are listed in `bench/DESIGN.md`: every
arm and pass that `bench/scripts/slower.txt` declares a loss of is in a code span
of *Acceptable losses* there, as `ARM:PASS`; an arm like another's, `ARM-more` or
`ARM-*`, is the other's.

And the Rust examples of the guides (`GUIDES`), which the tests compile with the
`testing` feature on, to naming nothing that is public behind it alone.

Exit 0 green, 1 red.
"""
import os
import re
import subprocess
import sys

DOCS = ("docs/glossary.md", "docs/design.md")
DESIGN = "docs/design.md"
ENCRYPTION = "docs/encryption.md"
MEASURED = "docs/measurements.md"
SEAMS = re.compile(r"^- An arm may set an option that a program cannot\..*?alone:(.*?)\. Others", re.M | re.S)
SLOWER, LOSSES = "bench/scripts/slower.txt", "bench/DESIGN.md"
GUIDES = ("docs/rust.md", ENCRYPTION, "web/README.md")
RUST = re.compile(r"^```rust[^\n]*\n(.*?)^```", re.M | re.S)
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
# A public item; and the attribute that leaves it out of the crate as shipped.
PUBLIC = r"^[ \t]*pub (?:unsafe )?(?:(?:fn|struct|enum|trait|const|static|type|mod|union) {n}\b|{n}:).*$"
SEAM = re.compile(r"#\[cfg\((?!not\b).*feature = \"testing\"")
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
        self.held = {}
        self.items = None

    def defines(self, name, text):
        n = re.escape(name)
        return re.search(
            rf"\b(?:fn|struct|enum|trait|const|static|type|mod|union)\s+{n}\b"
            rf"|^\s*(?:pub(?:\([^)]*\))?\s+)?{n}\s*:"
            + (rf"|^\s*{n}\s*(?:,|\(|\{{|=|$)" if name[:1].isupper() else ""),
            lines_with(name, text),
            re.M,
        )

    def lines(self, name):
        """The lines that hold `name`, by file: the patterns are slow over
        the whole source, and each asks about one line."""
        if name not in self.held:
            self.held[name] = {}
            for p, text in self.rust.items():
                got, at = [], text.find(name)
                while at >= 0:
                    end = text.find("\n", at)
                    end = len(text) if end < 0 else end
                    got.append(text[text.rfind("\n", 0, at) + 1 : end])
                    at = text.find(name, end)
                if got:
                    self.held[name][p] = "\n".join(got)
        return self.held[name]

    def module(self, name):
        """The files of the module `name`, where it is one."""
        return [p for p in self.rust if p.endswith(f"/{name}.rs") or p.endswith(f"/{name}/mod.rs")]

    @staticmethod
    def attributes(text, at):
        """The attributes on the item whose line starts at `at`."""
        out = []
        while at:
            start = text.rfind("\n", 0, at - 1) + 1
            line = text[start:at].strip()
            if not line.startswith("#["):
                break
            out.append(line)
            at = start
        return "\n".join(out)

    def public(self):
        """The attributes on each public item under src/, by its name."""
        if self.items is None:
            self.items = {}
            for p, text in self.rust.items():
                if p.startswith("src/"):
                    for m in re.finditer(PUBLIC.replace("{n}", f"({IDENT})"), text, re.M):
                        self.items.setdefault(m[1] or m[2], []).append(self.attributes(text, m.start()))
        return self.items

    def item(self, span):
        """Why the item path `span` is not in the source, or None."""
        segs = span.removesuffix("()").split("::")
        if segs[0] in ("supdb", "crate"):
            segs = segs[1:]
        scope = list(self.rust)
        for i, seg in enumerate(segs):
            having = self.lines(seg)
            here = [p for p in scope if p in having and self.defines(seg, having[p])]
            impls = re.compile(rf"^impl\b[^{{;\n]*\b{re.escape(seg)}\b", re.M)
            mods = self.module(seg)
            if not here and not (i == 0 and mods):
                where = "the Rust source" if i == 0 else f"a file that defines `{segs[i - 1]}` or has an impl of it"
                return f"`{seg}` is defined in no file of {where}"
            # What follows a module is in its file; what follows a type is
            # in a file that defines the type or has an impl of it.
            within, scope = scope, mods if mods else [p for p in self.rust if p in here or p in having and impls.search(having[p])]
        # The last segment, in the files it was looked for in.
        attrs = [self.attributes(self.rust[p], m.start()) for p in within if p.startswith("src/") and segs[-1] in self.rust[p]
                 for m in re.finditer(PUBLIC.replace("{n}", re.escape(segs[-1])), self.rust[p], re.M)]
        if len(segs) > 1 and attrs and all(SEAM.search(a) for a in attrs):
            return f"`{segs[-1]}` is public behind the `testing` feature alone"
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
    """Each row of the table under HELD names a test, and one of a file the
    words above the table name: a path, or a module of the source."""
    m = re.search(rf"^#+ {HELD}\n(.*?)(?=^#|\Z)", text, re.M | re.S)
    head, _, table = m.group(1).partition("\n|---") if m else ("", "", "")
    lines = [ln[2:] for ln in table.split("\n") if ln.startswith("| ")]
    if not lines:
        return [f"named: {name}: no table under \"{HELD}\""]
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


def check_citation(cff, log, manifest):
    """The citation's version and date are the newest release's, and its
    licence and repository the manifest's."""
    said = dict(re.findall(r'^([\w-]+): *"?([^"\n]*?)"?$', cff, re.M))
    toml = dict(re.findall(r'^([\w-]+) = "([^"]*)"$', manifest, re.M))
    top = re.search(r"^## (\d+\.\d+\.\d+) \((\d{4}-\d\d-\d\d)\)$", log, re.M)
    if not top:
        return ["named: CHANGELOG.md: no release with a date"]
    want = {"version": top[1], "date-released": top[2], "license": toml.get("license"), "repository-code": toml.get("repository")}
    return [f"named: CITATION.cff: {k} is {said.get(k)}, not {v}" for k, v in want.items() if v is None or said.get(k) != v]


def check_guide(name, text, src):
    """No Rust example of a guide names an item that only the `testing`
    feature makes public."""
    public = src.public()
    words = dict.fromkeys(w for block in RUST.findall(text) for w in re.findall(IDENT, block))
    return [f"named: {name}: an example names `{w}`, public behind the `testing` feature alone"
            for w in words if public.get(w) and all(SEAM.search(a) for a in public[w])]


def check_seams(name, text, src):
    """The options the text names that only the `testing` feature makes public
    are those its list of them has."""
    m = SEAMS.search(text)
    if not m:
        return [f"named: {name}: no list of the options a program cannot set"]
    listed = set(SPAN.findall(m[1]))
    named = {s.removeprefix("Options::") for s in spans(text) if s.startswith("Options::")}
    seams = {n for n in named if src.public().get(n) and all(SEAM.search(a) for a in src.public()[n])}
    out = [f"named: {name}: `Options::{n}` is public behind the `testing` feature alone, and is not listed so" for n in sorted(seams - listed)]
    return out + [f"named: {name}: `{n}` is listed as an option a program cannot set, and is none the text names" for n in sorted(listed - seams)]


def check_losses(slower, text):
    """Every arm and pass a loss is declared of is in *Acceptable losses*."""
    m = re.search(r"^## Acceptable losses\n(.*?)(?=^## |\Z)", text, re.M | re.S)
    if not m:
        return [f"named: {LOSSES}: no section \"Acceptable losses\""]
    listed = set(spans(m[1]))
    out = []
    for line in slower.splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        arm, _, rest = line.split("\t")[0].partition(":")
        of = rest.partition(":")[0]
        parts = arm.split("-")
        if not any("-".join(parts[:n]) + ":" + of in listed for n in range(len(parts), 0, -1)):
            out.append(f"named: {LOSSES}: the loss {SLOWER} declares of `{arm}:{of}` is not among the acceptable losses")
    return list(dict.fromkeys(out))


def check_parts(text, manifests):
    """Every crate a manifest depends on from outside this tree is named."""
    names = set()
    for m in manifests:
        for table in re.findall(r"^\[(?:[^\]\n]*\.)?(?:dev-|build-)?dependencies\]\n(.*?)(?=^\[|\Z)", m, re.M | re.S):
            names |= {n for n, how in re.findall(r"^([\w-]+) = (.*)$", table, re.M) if "path = " not in how}
        # A dependency with a table of its own.
        for n, table in re.findall(r"^\[(?:[^\]\n]*\.)?(?:dev-|build-)?dependencies\.([\w-]+)\]\n(.*?)(?=^\[|\Z)", m, re.M | re.S):
            if not re.search(r"^path = ", table, re.M):
                names.add(n)
    if not names:
        return ["named: THIRD-PARTY.md: the manifests name no dependency"]
    return [f"named: THIRD-PARTY.md: `{n}` is not named" for n in sorted(names - set(spans(text)))]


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
            "src/seam.rs": "pub struct Opts {\n    #[cfg(feature = \"testing\")]\n    #[doc(hidden)]\n    pub hidden: bool,\n"
            "    #[cfg(not(feature = \"testing\"))]\n    pub shipped: bool,\n    #[doc(hidden)]\n    pub plain: bool,\n"
            "    #[cfg(feature = \"testing\")]\n    pub twice: bool,\n}\nimpl Opts {\n    fn hidden(&self) {}\n    pub fn twice(&self) {}\n}\n",
            "src/alpha.rs": "pub struct Inner;\nimpl Inner {\n    pub fn go(&self) {}\n}\npub const LIMIT_BYTES: usize = 1;\n"
            "pub enum Kind {\n    First,\n    Second(u8),\n}\n",
            "bench/gamma.rs": "impl Inner {\n    fn far(&self) {}\n}\n",
            "scripts/run.sh": "ls seg-1.sup\nexport ALPHA_SWITCH=1\n",
        }
    )
    green = ["src/alpha.rs", "src", "Outer::field", "alpha::Inner", "Inner::go", "Inner::far", "supdb::alpha::Kind", "Kind::Second",
             "LIMIT_BYTES", "ALPHA_SWITCH", "Inner", "seg-<n>.sup", "ls seg-1.sup",
             "Opts::shipped", "Opts::plain", "Opts::twice"]
    refused = ["alpha.rs", "Outer::far", "lib/alpha.rs", "src/beta.rs", "Outer::gone", "alpha::Outer", "Inner::field", "Gone", "LIMIT_BITS", "par-<n>.sup",
               "beta::Inner", "Kind::Third", "Opts::hidden"]
    for span in green:
        if src.holds(span):
            print(f"named red: `{span}` refused: {src.holds(span)}", file=sys.stderr)
            return 1
    for span in refused:
        if not src.holds(span):
            print(f"named red: `{span}` let through", file=sys.stderr)
            return 1
    table = "## The source by file\n\n| file | what |\n|---|---|\n| `src/lib.rs`, `src/seam.rs` | a |\n"
    cases = [
        ("a file under src/ the table leaves out", table, 1),
        ("a table of every file", table + "| `src/alpha.rs` | b |\n", 0),
        ("two files in a row", "## The source by file\n\n| file | what |\n|---|---|\n| `src/lib.rs`, `src/alpha.rs`, `src/seam.rs` | a |\n", 0),
        ("a file named twice", table + "| `src/alpha.rs` | b |\n| `src/alpha.rs` | c |\n", 1),
        ("a file that is gone", table + "| `src/alpha.rs` | b |\n| `src/beta.rs` | c |\n", 1),
        ("no table", "## Another section\n", 1),
    ]
    for what, text, want in cases:
        got = len(check_table("red", text, src))
        if got != want:
            print(f"named red: {what}: {got} lines, not {want}", file=sys.stderr)
            return 1
    held = f"#### {HELD}\n\nEach held by a test (`src/lib.rs`, or `alpha`'s own):\n\n| What | Test |\n|---|---|\n"
    tests = Source({"src/lib.rs": "#[test]\nfn it_is_so() {}\nfn it_is_not_one() {}\n",
                    "src/alpha.rs": "#[test]\n#[cfg(unix)]\nfn that_is_so() {}\n",
                    "src/beta.rs": "#[test]\nfn it_is_elsewhere() {}\n"})
    cases = [
        ("each line held", held + "| one | `it_is_so` |\n| two | `that_is_so` |\n", 0),
        ("a line that names no test", held + "| one | `it_is_so` |\n| `two` | |\n", 1),
        ("a test of a file the words do not name", held + "| one | `it_is_elsewhere` |\n", 1),
        ("a function that is no test", held + "| one | `it_is_not_one` |\n", 1),
        ("a test that is gone beside one that is not", held + "| one | `it_is_so`, `it_was_so_once` |\n", 1),
        ("no row", held, 1),
        ("no section", "#### Another\n\n| What | Test |\n|---|---|\n| one | `it_is_so` |\n", 1),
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
    log = "## Unreleased\n\n## 0.2.0 (2027-01-02)\n\n## 0.1.0 (2026-12-03)\n"
    toml = '[package]\nlicense = "MIT"\nrepository = "https://a.b"\n'
    cff = 'version: 0.2.0\ndate-released: 2027-01-02\nlicense: MIT\nrepository-code: "https://a.b"\n'
    cites = [("a true citation", cff, log, 0), ("no dated release", cff, "## Unreleased\n", 1)]
    cites += [(f"a citation with {a} for {b}", cff.replace(b, a), log, 1)
              for a, b in (("0.1.0", "0.2.0"), ("2026-12-03", "2027-01-02"), ("ISC", "MIT"), ("a.c", "a.b"))]
    for what, text, changes, want in cites:
        got = len(check_citation(text, changes, toml))
        if got != want:
            print(f"named red: {what}: {got} lines, not {want}", file=sys.stderr)
            return 1
    deps = ['[dependencies]\none = "1"\nown = { path = ".." }\n\n[build-dependencies]\ntwo = "1"\n',
            "[target.'cfg(x)'.dev-dependencies]\nthree = { version = \"1\" }\n[features]\nfour = []\n",
            '[dependencies.five]\nversion = "1"\n\n[target.\'cfg(x)\'.dependencies.six]\npath = ".."\n']
    for text, want in (("`one` `two`, `three` `five`", 0), ("`one` `three` `five`", 1), ("`one` `two` `five`", 1),
                       ("`two` `three` one `five`", 1), ("`one` `two` `three`", 1)):
        got = len(check_parts(text, deps))
        if got != want:
            print(f"named red: the parts {text}: {got} lines, not {want}", file=sys.stderr)
            return 1
    for what, text, want in (("a seam", "```rust,no_run\nOpts { hidden: true };\n```\n", 1),
                             ("what ships", "```rust\nOpts { shipped: true, plain: true, twice: true };\n```\n", 0),
                             ("a seam outside Rust", "```sh\nhidden\n```\nhidden\n", 0)):
        got = len(check_guide("guide", text, src))
        if got != want:
            print(f"named red: a guide with {what}: {got} lines, not {want}", file=sys.stderr)
            return 1
    opened = "- An arm may set an option that a program cannot. These stand alone: "
    for what, text, want in (("its seam listed", opened + "`hidden`. Others\n\n`Options::hidden` `Options::plain`", 0),
                             ("a seam not listed", opened + "`none`. Others\n\n`Options::hidden`", 2),
                             ("one listed that ships", opened + "`hidden`, `plain`. Others\n\n`Options::hidden` `Options::plain`", 1),
                             ("one listed that nothing names", opened + "`hidden`. Others\n", 1),
                             ("no list", "`Options::plain`", 1)):
        got = len(check_seams("measured", text, src))
        if got != want:
            print(f"named red: measurements with {what}: {got} lines, not {want}", file=sys.stderr)
            return 1
    kept = "## Acceptable losses\n\n- `a:p` and `a-b:q`\n\n## Next\n\n`a:r`\n"
    for line, want in (("a:p:10\trate\t-5%\twhy", 0), ("a-c*:p:*\trate\t-5%\twhy", 0), ("a-b:q:10\tr\t-5%\twhy", 0),
                       ("a:q:10\tr\t-5%\twhy", 1), ("a:r:10\tr\t-5%\twhy", 1), ("ab:p:10\tr\t-5%\twhy", 1),
                       ("# a:r:10\n\n", 0), ("a:r:10\tr\t-1%\tw\na:r:30\tr\t-1%\tw", 1)):
        got = len(check_losses(line, kept))
        if got != want:
            print(f"named red: the loss {line!r}: {got} lines, not {want}", file=sys.stderr)
            return 1
    if not check_losses("", "## Next\n"):
        print("named red: a design with no acceptable losses is let through", file=sys.stderr)
        return 1
    if not check_parts("`one`", ["[package]\n"]):
        print("named red: manifests with no dependency are let through", file=sys.stderr)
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
    for name in GUIDES:
        with open(name, encoding="utf-8") as f:
            bad += check_guide(name, f.read(), src)
    held = {}
    for p in ("CITATION.cff", "CHANGELOG.md", "Cargo.toml", "THIRD-PARTY.md", MEASURED, SLOWER, LOSSES):
        with open(p, encoding="utf-8") as f:
            held[p] = f.read()
    bad += check_citation(held["CITATION.cff"], held["CHANGELOG.md"], held["Cargo.toml"])
    bad += check_seams(MEASURED, held[MEASURED], src) + check_losses(held[SLOWER], held[LOSSES])
    bad += check_parts(held["THIRD-PARTY.md"], [t for p, t in src.files.items() if p == "Cargo.toml" or p.endswith("/Cargo.toml")])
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
