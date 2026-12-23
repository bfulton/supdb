#!/usr/bin/env python3
"""The engine's lines no test reached, by file and function (scripts/cover.sh).

    python3 scripts/cover.py ROOT LCOV OUT [LIST]
    python3 scripts/cover.py --relist ROOT LCOV OUT LIST
    python3 scripts/cover.py --entered FUNCTIONS LCOV

ROOT is the repository, LCOV what `llvm-cov export -format=lcov` wrote of
the instrumented test binaries after their run, and OUT the report this
writes. A line is the engine's when it is under ROOT/src, outside every
item that only a test build compiles (`#[cfg(test)]`, `#[cfg(all(test,
...))]`), and more than closing braces; it is unreached when the profile
counts it and counts it zero. A line the compiler made no code for on this
host (another platform's `cfg`, a declaration) is in no profile and is
neither.

A function is named from the source, not from its symbol: the modules,
impls and functions a line lies inside, so that a closure's lines are its
function's and a name is the same on every host and toolchain.

OUT holds one row a function with unreached lines, tab separated:

    file  function  unreached  of  lines

where `of` is the function's counted lines and `lines` the unreached ones
as ranges, then one `#` line a file and a total. The engine's parts are read
as the one module they are: a function of any is under `src/db.rs`, with its
lines after its part's name.

LIST is the list the counts are held to (tests/data/unreached.txt: file,
function, count, kind, reason). A function with more unreached lines than
its row, or with some and no row, is red; a row a run counts fewer for is
printed as one that can go down, and fails nothing; and every row of kind
`race` is printed with what the run read beside it. `--relist` writes LIST
again from the run, each row's kind and reason kept.

`--entered` holds LCOV to the profile it was read from, whose functions
FUNCTIONS lists (`llvm-profdata show --all-functions`): each of the engine's
the profile counts an entry of is entered in LCOV too. llvm-cov drops a function's counts
where it finds them under another hash than the binary's, and its lines then
read as unreached. Exit 0, or 1 and `cover: could not read the profile: ...`.

The last line printed is the verdict, and the exit is:

    0  `cover: N lines unreached ...` with no LIST, or `cover: green: ...`
    1  `cover: RED: ...`: unreached lines the list does not hold
    2  `cover: could not read the profile: ...`: no record of the engine's
       sources, a source the profile names that is not in the tree or a
       line past its end, a file in which no line was reached, a source
       this cannot parse, or a LIST that does not read
"""

import os
import re
import sys


class Unreadable(Exception):
    pass


def blank(src):
    """`src` with every comment, string and character literal's content
    replaced by spaces, newlines kept, so that braces and keywords in the
    result are code."""
    out = []
    i, n = 0, len(src)

    def keep(a, b):
        out.append("".join(c if c == "\n" else " " for c in src[a:b]))

    while i < n:
        c = src[i]
        two = src[i : i + 2]
        if two == "//":
            j = src.find("\n", i)
            j = n if j < 0 else j
            keep(i, j)
            i = j
        elif two == "/*":
            depth, j = 1, i + 2
            while j < n and depth:
                if src[j : j + 2] == "/*":
                    depth, j = depth + 1, j + 2
                elif src[j : j + 2] == "*/":
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            keep(i, j)
            i = j
        elif c == '"' or (
            c in "rb" and re.match(r'(?:b?r#*"|b")', src[i : i + 80]) and not _ident_before(src, i)
        ):
            m = re.match(r'(b?r)(#*)"', src[i : i + 80])
            if m:
                close = '"' + m.group(2)
                j = src.find(close, i + m.end())
                if j < 0:
                    raise Unreadable("a raw string with no end")
                j += len(close)
            else:
                j = i + (2 if c == "b" else 1)
                while j < n and src[j] != '"':
                    j += 2 if src[j] == "\\" else 1
                if j >= n:
                    raise Unreadable("a string with no end")
                j += 1
            out.append('"')
            keep(i + 1, j - 1)
            out.append('"')
            i = j
        elif c == "'":
            # A character literal, or a lifetime: the literal closes within
            # a few characters, and a lifetime never closes.
            m = re.match(r"'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^\\'])'", src[i : i + 16])
            if m:
                out.append("'")
                keep(i + 1, i + m.end() - 1)
                out.append("'")
                i += m.end()
            else:
                out.append(c)
                i += 1
        else:
            out.append(c)
            i += 1
    return "".join(out)


def _ident_before(src, i):
    return i > 0 and (src[i - 1].isalnum() or src[i - 1] == "_")


TOKEN = re.compile(r"#!?\[|[A-Za-z_][A-Za-z0-9_]*|[{}();\[\]]|\S")
QUALIFIERS = re.compile(r'^\s*(?:(?:pub(?:\([^)]*\))?|unsafe|const|async|default|extern(?:\s*"[^"]*")?)\s+)*$')
TEST_CFG = re.compile(r"cfg\(\s*(?:test\s*\)|all\(\s*test\b)")


def scan(src, code=None):
    """For each line of `src` (1-based): (names, test), the named scopes the
    line's first code lies in and whether a test build alone compiles it.
    `code` is `blank(src)` where the caller has it."""
    code = blank(src) if code is None else code
    line_at = [0]
    for m in re.finditer("\n", code):
        line_at.append(m.end())
    nlines = len(line_at)

    def line_of(pos):
        lo, hi = 0, nlines - 1
        while lo < hi:
            mid = (lo + hi + 1) // 2
            if line_at[mid] <= pos:
                lo = mid
            else:
                hi = mid - 1
        return lo + 1

    toks = [(m.group(), m.start()) for m in TOKEN.finditer(code)]
    # The scope stack: [name or None, test, kind, bracket depth]. A scope is
    # a brace's ("brace"), or a test attribute's that has met no brace yet
    # ("attr"): that one ends at the `;` or `,` that ends what it is on, or
    # becomes the brace's that opens it.
    stack = []
    marks = []  # (position, names, test): the state from there on
    pending = None  # an item's header read as far as its name: (name, depth)
    paren = 0
    prev = ""
    i = 0

    def state(extra=None):
        names = tuple(s[0] for s in stack if s[0])
        if extra:
            names += (extra,)
        return names, any(s[1] for s in stack)

    def attr_on_top():
        return bool(stack) and stack[-1][2] == "attr" and stack[-1][3] == paren

    while i < len(toks):
        t, pos = toks[i]
        if t in ("#[", "#!["):
            # An attribute, to its closing bracket.
            depth, j = 1, i + 1
            while j < len(toks) and depth:
                depth += toks[j][0] in ("[", "#[", "#![")
                depth -= toks[j][0] == "]"
                j += 1
            text = code[pos : toks[j - 1][1] + 1]
            if t == "#[" and TEST_CFG.search(text) and not attr_on_top():
                stack.append([None, True, "attr", paren])
                marks.append((pos,) + state())
            i = j
            prev = "]"
            continue
        if t in "([":
            paren += 1
        elif t in ")]":
            paren -= 1
        elif t in ("fn", "mod", "trait", "impl", "macro_rules") and pending is None:
            nxt = toks[i + 1][0] if i + 1 < len(toks) else ""
            name = None
            if t == "macro_rules":
                if nxt == "!" and i + 2 < len(toks):
                    name = f"macro {toks[i + 2][0]}"
            elif t == "impl":
                # An item, not `impl Trait` in a signature or a type.
                if paren == 0 and prev in ("", "{", "}", ";", "]", "unsafe", "default"):
                    j = i + 1
                    while j < len(toks) and toks[j][0] not in ("{", ";"):
                        j += 1
                    head = code[pos : toks[j][1]] if j < len(toks) else "impl"
                    head = re.sub(r"\bwhere\b.*", "", head, flags=re.S)
                    name = " ".join(head.split())
                    name = re.sub(r"\s*([<>,&:])\s*", r"\1", name).replace(",", ", ")
            elif re.match(r"[A-Za-z_$]", nxt) and prev != ".":
                name = f"{t} {nxt}"
            if name:
                pending = (name, paren)
                # The item begins where its line's qualifiers do.
                start = line_at[line_of(pos) - 1]
                lead = code[start:pos]
                at = start + len(lead) - len(lead.lstrip()) if QUALIFIERS.match(lead) else pos
                marks.append((at,) + state(extra=name))
        elif t == "{":
            name = None
            if pending is not None and paren == pending[1]:
                name = pending[0]
                pending = None
            if attr_on_top():
                stack[-1] = [name, True, "brace", paren]
            else:
                stack.append([name, False, "brace", paren])
            marks.append((pos + 1,) + state())
        elif t == "}":
            while stack and stack[-1][2] == "attr":
                stack.pop()
            if not stack:
                raise Unreadable(f"a closing brace with none open, line {line_of(pos)}")
            stack.pop()
            marks.append((pos + 1,) + state())
        elif t in (";", ","):
            moved = False
            if t == ";" and pending is not None and paren == pending[1]:
                # A declaration with no body: `mod x;`, a trait's method.
                pending = None
                moved = True
            if attr_on_top():
                stack.pop()
                moved = True
            if moved:
                marks.append((pos + 1,) + state())
        prev = t
        i += 1
    if stack or paren:
        raise Unreadable("braces or brackets left open at the end")

    # A line's state is the last mark at or before its first code.
    res = [((), False)] * (nlines + 2)
    marks.sort(key=lambda m: m[0])
    k = 0
    cur = ((), False)
    for ln in range(1, nlines + 1):
        start = line_at[ln - 1]
        end = line_at[ln] if ln < nlines else len(code)
        m = re.search(r"\S", code[start:end])
        first = start + (m.start() if m else 0)
        while k < len(marks) and marks[k][0] <= first:
            cur = (marks[k][1], marks[k][2])
            k += 1
        res[ln] = cur
    return res


def read_lcov(path, src_root):
    """{file under src_root: {line: count}}, counts summed over records."""
    files = {}
    cur = None
    with open(path, encoding="utf-8", errors="replace") as f:
        for raw in f:
            raw = raw.rstrip("\n")
            if raw.startswith("SF:"):
                p = os.path.realpath(raw[3:])
                cur = files.setdefault(p, {}) if p.startswith(src_root + os.sep) else None
            elif raw.startswith("DA:") and cur is not None:
                ln, cnt = raw[3:].split(",")[:2]
                cur[int(ln)] = cur.get(int(ln), 0) + int(cnt)
            elif raw == "end_of_record":
                cur = None
    return files


def lost(functions, lcov):
    """[(function, [(hash, entries)])] of those `functions` counts an entry
    of and `lcov` none; and how many it counts an entry of."""
    counted, entered = {}, {}
    with open(functions, encoding="utf-8", errors="replace") as f:
        for line in f:
            if m := re.match(r"  (\S.*):$", line):
                name = m[1]
            elif m := re.match(r"    Hash: (\S+)", line):
                at = m[1]
            elif m := re.match(r"    Function count: (\d+)", line):
                counted.setdefault(name, []).append((at, int(m[1])))
    with open(lcov, encoding="utf-8", errors="replace") as f:
        for line in f:
            if line.startswith("FNDA:"):
                n, name = line[5:].rstrip("\n").split(",", 1)
                entered[name] = max(entered.get(name, 0), int(n))
    ran = {f: at for f, at in counted.items() if any(n for _, n in at)}
    # The engine's alone: a libc function a test binary stands in for has as
    # many bodies as binaries, and no line of the engine's.
    ran = {f: at for f, at in ran.items() if "5supdb" in f}
    return sorted((f, at) for f, at in ran.items() if not entered.get(f)), len(ran)


def ranges(lines):
    out, start, last = [], None, None
    for ln in lines:
        if start is None:
            start = last = ln
        elif ln == last + 1:
            last = ln
        else:
            out.append((start, last))
            start = last = ln
    if start is not None:
        out.append((start, last))
    return ",".join(str(a) if a == b else f"{a}-{b}" for a, b in out)


def engine_parts(root):
    """The files `src/db.rs` is made of: its parts, which it declares under
    "The engine, by part.", and its tests' modules (`src/db/tests/`), as two
    sets. Empty where the tree has no such module."""
    try:
        with open(os.path.join(root, "src/db.rs"), encoding="utf-8") as f:
            src = f.read()
    except OSError:
        return set(), set()
    parts = src.partition("\n// The engine, by part.")[2].partition("\n\n")[0]
    return (
        {f"src/db/{m}.rs" for m in re.findall(r"^mod (\w+);$", parts, re.M)},
        {f"src/{m}" for m in re.findall(r'^#\[path = "(db/tests/\w+\.rs)"\]$', src, re.M)},
    )


def report(root, lcov):
    root = os.path.realpath(root)
    src_root = os.path.join(root, "src")
    try:
        files = read_lcov(lcov, src_root)
    except (OSError, ValueError) as e:
        raise Unreadable(f"{lcov}: {e}")
    if not files:
        raise Unreadable(f"{lcov} has no record of a source under {src_root}")
    parts, tests = engine_parts(root)
    found, per_file = {}, []
    for path in sorted(files):
        rel = os.path.relpath(path, root)
        if rel in tests:
            continue
        try:
            with open(path, encoding="utf-8") as f:
                src = f.read()
        except OSError as e:
            raise Unreadable(f"the profile names {rel}, which does not read: {e}")
        try:
            code = blank(src)
            where = scan(src, code)
        except Unreadable as e:
            raise Unreadable(f"{rel}: {e}")
        text = code.split("\n")
        funcs = {}
        counted = missed = 0
        for ln, cnt in sorted(files[path].items()):
            if ln >= len(where):
                raise Unreadable(f"the profile counts line {ln} of {rel}, past its end: the tree is not the one that ran")
            names, test = where[ln]
            # A line of closing braces alone is the way out of a block and
            # no code of its own: counted zero where the block's every
            # path leaves it before its end, which is no line to test.
            if test or NO_CODE.fullmatch(text[ln - 1]):
                continue
            counted += 1
            f = funcs.setdefault("::".join(names) or "(no item)", [0, []])
            f[0] += 1
            if cnt == 0:
                missed += 1
                f[1].append(ln)
        if counted and missed == counted:
            raise Unreadable(f"no line of {rel} was reached: its counts were not read")
        per_file.append((rel, counted, missed))
        for name, (of, miss) in funcs.items():
            # A part of the engine is a file and not a module: its function
            # is the engine's, and its lines say which file they are in.
            part = rel in parts
            row = found.setdefault(("src/db.rs" if part else rel, name), [0, 0, []])
            row[0] += len(miss)
            row[1] += of
            if miss:
                row[2].append((os.path.basename(rel) + ":" if part else "") + ranges(miss))
    rows = [(rel, name, miss, of, " ".join(at)) for (rel, name), (miss, of, at) in found.items() if miss]
    rows.sort(key=lambda r: (r[0], -r[2], r[1]))
    return rows, per_file


NO_CODE = re.compile(r"[\s{}()\[\];,]*")

LIST_HEAD = """\
# The engine's lines no test reaches, a row a function (scripts/check.sh
# cover measures them; scripts/ratchet.py holds every count to going down).
# Columns, tab-separated:
#   file  function  count  kind  reason
# function: the modules, impls and functions the lines lie in, as the source
#           names them (scripts/cover.py).
# count:    the function's lines the test group's run counts zero. The cover
#           group fails where a run counts more, or counts any in a function
#           with no row, and says which rows a run counts fewer for.
# kind:     untested    no test yet; the one kind that needs no reason
#           failure     a failure's path no test's seam or input reaches
#           defect      a check against a state the code cannot produce
#           platform    another platform's, or a group's outside the test
#                       group, named
#           switch      reached under a switch's group alone, named
#           arm         an option's arm, or a count only the suite reads
#           diagnostic  a trace or a dump a person asks for
#           compiler    run by the compiler, not by the program
#           race        a branch only some schedules reach, at the largest
#                       count a run has read, its reason naming the runs.
#                       A line reached by luck is an untested state: each
#                       such row is owed a test that holds the state
#                       through a seam, and loses the kind with it. A
#                       function a run newly moves is a race row added
#                       with its raise declared (scripts/raises.txt),
#                       naming the two runs.
# The group runs by hand (.github/workflows/cover.yml) while a race row
# stands. It goes back to every change once three whole runs in a row on an
# unchanged tree agree on every row.
"""


def read_list(path):
    """{(file, function): [count, kind, reason]} of a list as LIST_HEAD
    describes it; scripts/ratchet.py holds its form."""
    out = {}
    with open(path, encoding="utf-8") as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\n")
            if not line.strip() or line.startswith("#"):
                continue
            c = line.split("\t")
            if len(c) < 4 or not c[2].isdigit() or (c[0], c[1]) in out:
                raise Unreadable(f"{path} line {n}: not a row of the list, or one twice: {line}")
            out[(c[0], c[1])] = [int(c[2]), c[3], c[4] if len(c) > 4 else ""]
    return out


def write_list(path, rows, old):
    """The list made again from a run's rows, a row's kind and reason kept
    where the list had the function."""
    with open(path, "w", encoding="utf-8") as f:
        f.write(LIST_HEAD)
        for rel, name, miss, _, _ in rows:
            _, kind, reason = old.get((rel, name), [0, "untested", ""])
            f.write("\t".join([rel, name, str(miss), kind, reason]).rstrip("\t") + "\n")


def held_to_profile(functions, lcov):
    try:
        gone, ran = lost(functions, lcov)
    except (OSError, ValueError) as e:
        gone, ran = [], 0
        print(e)
    for f, at in gone[:20]:
        print(f"  {f}: " + ", ".join(f"{n} entries under {h}" for h, n in at))
    if not ran:
        print(f"cover: could not read the profile: {functions} counts an entry of no function")
    elif gone:
        print(f"cover: could not read the profile: {len(gone)} of the {ran} functions it counts read as never entered")
    return 1 if gone or not ran else 0


def main(argv):
    if len(argv) == 4 and argv[1] == "--entered":
        return held_to_profile(*argv[2:])
    relist = len(argv) > 1 and argv[1] == "--relist"
    if relist:
        del argv[1]
    if len(argv) not in (4, 5) or (relist and len(argv) != 5):
        print(__doc__, file=sys.stderr)
        return 2
    root, lcov, out = argv[1:4]
    held = argv[4] if len(argv) == 5 else None
    try:
        rows, per_file = report(root, lcov)
        listed = read_list(held) if held and (os.path.exists(held) or not relist) else {}
    except (Unreadable, OSError) as e:
        print(f"cover: could not read the profile: {e}")
        return 2
    counted = sum(c for _, c, _ in per_file)
    missed = sum(m for _, _, m in per_file)
    with open(out, "w", encoding="utf-8") as f:
        f.write("# The engine's lines no test reached (scripts/check.sh cover).\n")
        f.write("# file\tfunction\tunreached\tof\tlines\n")
        for r in rows:
            f.write("\t".join(str(x) for x in r) + "\n")
        for rel, c, m in per_file:
            f.write(f"# {rel}: {m} of {c} lines unreached\n")
        f.write(f"# total: {missed} of {counted} lines unreached in {len(rows)} functions\n")
    width = max(len(rel) for rel, _, _ in per_file)
    for rel, c, m in per_file:
        print(f"  {rel:<{width}}  {m:>6} of {c:>6}")
    total = f"{missed} lines unreached of {counted}, in {len(rows)} functions ({out})"
    if relist:
        write_list(held, rows, listed)
        print(f"cover: {held} made again from this run")
        print(f"cover: {total}")
        return 0
    if held is None:
        print(f"cover: {total}")
        return 0
    over, under = [], 0
    seen = set()
    got = {(rel, name): miss for rel, name, miss, _, _ in rows}
    # Every row a schedule moves, with what this run read beside it.
    for (rel, name), have in sorted(listed.items()):
        if have[1] == "race":
            print(f"  race: {rel}\t{name}: {got.get((rel, name), 0)} this run, its row {have[0]}")
    for rel, name, miss, _, lines in rows:
        seen.add((rel, name))
        have = listed.get((rel, name))
        if have is None:
            over.append(f"  {rel}\t{name}: {miss} unreached and no row: lines {lines}")
        elif miss > have[0]:
            over.append(f"  {rel}\t{name}: {miss} unreached, its row says {have[0]}: lines {lines}")
        elif miss < have[0]:
            under += 1
            print(f"  can go down: {rel}\t{name}: {have[0]} -> {miss}")
    for (rel, name), have in sorted(listed.items()):
        if (rel, name) not in seen and have[0] > 0:
            under += 1
            print(f"  can go down: {rel}\t{name}: {have[0]} -> 0 (the row can go)")
    if over:
        print(f"cover: lines unreached past {held}:")
        for o in over:
            print(o)
        print(f"cover: RED: {len(over)} functions have unreached lines their rows do not hold; {total}")
        return 1
    print(f"cover: green: {total}, every one in a row of {held}; {under} rows can go down")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
