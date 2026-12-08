#!/usr/bin/env python3
"""The engine's lines no test reached, by file and function (scripts/cover.sh).

    python3 scripts/cover.py ROOT LCOV OUT

ROOT is the repository, LCOV what `llvm-cov export -format=lcov` wrote of
the instrumented test binaries after their run, and OUT the report this
writes. A line is the engine's when it is under ROOT/src and outside every
item that only a test build compiles (`#[cfg(test)]`, `#[cfg(all(test,
...))]`); it is unreached when the profile counts it and counts it zero. A
line the compiler made no code for on this host (another platform's `cfg`,
a declaration) is in no profile and is neither.

A function is named from the source, not from its symbol: the modules,
impls and functions a line lies inside, so that a closure's lines are its
function's and a name is the same on every host and toolchain.

OUT holds one row a function with unreached lines, tab separated:

    file  function  unreached  of  lines

where `of` is the function's counted lines and `lines` the unreached ones
as ranges, then one `#` line a file and a total. The last line printed is
the verdict, and the exit is:

    0  `cover: N lines unreached ...`: the profile was read whole
    2  `cover: could not read the profile: ...`: no record of the engine's
       sources, a source the profile names that is not in the tree or a
       line past its end, a file in which no line was reached, or a source
       this cannot parse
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


def scan(src):
    """For each line of `src` (1-based): (names, test), the named scopes the
    line's first code lies in and whether a test build alone compiles it."""
    code = blank(src)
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


def report(root, lcov):
    root = os.path.realpath(root)
    src_root = os.path.join(root, "src")
    try:
        files = read_lcov(lcov, src_root)
    except (OSError, ValueError) as e:
        raise Unreadable(f"{lcov}: {e}")
    if not files:
        raise Unreadable(f"{lcov} has no record of a source under {src_root}")
    rows, per_file = [], []
    for path in sorted(files):
        rel = os.path.relpath(path, root)
        try:
            with open(path, encoding="utf-8") as f:
                src = f.read()
        except OSError as e:
            raise Unreadable(f"the profile names {rel}, which does not read: {e}")
        try:
            where = scan(src)
        except Unreadable as e:
            raise Unreadable(f"{rel}: {e}")
        funcs = {}
        counted = missed = 0
        for ln, cnt in sorted(files[path].items()):
            if ln >= len(where):
                raise Unreadable(f"the profile counts line {ln} of {rel}, past its end: the tree is not the one that ran")
            names, test = where[ln]
            if test:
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
            if miss:
                rows.append((rel, name, len(miss), of, ranges(miss)))
    return rows, per_file


def main(argv):
    if len(argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    root, lcov, out = argv[1:]
    try:
        rows, per_file = report(root, lcov)
    except Unreadable as e:
        print(f"cover: could not read the profile: {e}")
        return 2
    rows.sort(key=lambda r: (r[0], -r[2], r[1]))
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
    print(f"cover: {missed} lines unreached of {counted}, in {len(rows)} functions ({out})")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
