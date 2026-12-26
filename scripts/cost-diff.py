#!/usr/bin/env python3
"""One probe's count, base against head, by function (scripts/cost.sh).

    cost-diff.py BASE.self HEAD.self OPS HOT BASE_HOT NAME MODE OWN

BASE.self and HEAD.self are `callgrind_annotate --inclusive=no
--threshold=100` outputs: each function's own instructions. The verdict is
by function and never by the total: a hot function that gains past its
slack fails, whatever the total did, and a total that moved with no hot
function gaining passes, since the total is the sum of every inlining
decision the compiler made and names no cost. A side whose toggle
collected under one instruction an operation fails as well: a toggle that
names no function reads zero on both sides, and zero against zero is no
count; and so does a side whose functions do not sum to its program total,
a listing cut at a threshold, which leaves out the small functions a cost
is added to first. Exit 0 green, 1 a hot gain, an empty or a partial side,
2 an input it cannot read.

MODE is `toggle` for a probe whose callgrind toggle collects the operation
alone, `whole` for one that collects the whole program; OWN is the
comma-separated path prefixes of the engine, the suite and the probe's own
crate (`supdb::,supdb_bench::,read_only::`). What is hot, and its slack:

  toggle  Every function compiled from source -- the engine's, the suite's,
          the probe's, and the standard library's and the dependencies'
          code built into the binary -- at TOGGLE_SLACK instructions over
          the whole run, not an operation: a toggle collects the operation
          on its own thread and nothing else, and against itself every such
          function has read the same to the instruction but a few that wait
          on another thread or a clock: the segment writer's look at its
          helper, inside the slack (28 apart in eight counts of
          commit_durable, half of them beside a busy loop a processor),
          and the landing probes' own wait for a thread to have exited and
          their reader's look at its room, which `@` lines hold to
          nothing; so a cost of one instruction a
          block or a piece of a probe's whole run is red where a slack an
          operation would let it through. A library function instantiated
          over the engine's types (`std::thread::local::LocalKey::with::<
          supdb_bench::engines::consume::{closure#0}>`) is keyed apart from
          its other monomorphs as `<name> (over the engine)`. A function
          with no source -- libc's, the allocator's, the loader's: its file
          is `./...`, `/usr/...` or `???` -- moves with the addresses of
          what it is handed, the point read's memcmp by most of an
          instruction a read between two runs of one build, so it fails only
          where it gains past LIB_SLACK an operation and past LIB_REL of its
          own count both, which a copy of twice the bytes at a step of every
          operation is, or, where a `~` line names it, past that line's
          bound alone.
  whole   Every function of OWN by name (`supdb::...`), and every function
          with a bare name and a file of the workspace (a `#[no_mangle]`
          helper), at WHOLE_SLACK an operation: these probes count the
          store's open, its background threads and its close beside their
          operations, so a function a background thread runs on a clock or
          polls while another works moves between two runs of one build,
          and the slack is the measured noise of the rest, ten times over.
          Libraries are not hot here: their counts follow the threads.

Where one function of a type or a module is gone from the probe and one is
new, a line names the two and the new one is held to the difference of their
counts, never by the total: it may be the old one renamed, or another that
does its work. The same holds for a closure of the two. The two are told from
every function of the type that counts more than the slack, those a line takes
out among them, and are held so only where the list holds both. With two gone
or two new past the slack, which became which is a guess, and each new one is
held to all of its count: a type renamed, or two functions of one, is a `+`
line of the head's list.

A line of HOT that begins with `@` names a function whose count follows how
long the run took and not what it did: one a background thread runs on a
clock, or one a wait makes at each look. A slower machine counts more of it
on one build, so no bound tells its noise from its cost. In a probe with no
toggle it is held to nothing, and is left out of the total the cipher's
build is held by (`cost-diff.py held LISTING HOT NAME`, which prints what is
left); under a toggle it is hot as any other, but in the probes a line written
`@probe,probe: path` names, which hold it to nothing in either mode.

Every line of HOT (scripts/cost-hot.txt, one path a line, as below) is hot
in both modes, at the mode's slack. A line that begins with `!` takes the
functions it matches back out in both modes. One that begins with `~` gives
the functions it matches a bound of their own, `~path BOUND`, BOUND in
instructions an operation, in place of the mode's slack, and, for a library
function under a toggle, of LIB_SLACK and LIB_REL both: a function whose
count follows the clock, another thread's timing or the heap's layout, by
as much as two runs of one build have been measured to move it, three times
over. It makes no function hot, so a library function in a probe with no
toggle is held to nothing still. Written so it holds in every probe with no
toggle; written `~probe,probe: path BOUND`, in those probes alone, whatever
their mode. Where several apply, the largest; two of one path in one
probe are refused.
`cost-diff.py gone HOT PROBE=MODE=SYMBOLS...` fails for each `~` or `@` line
whose function is in no binary its probes run.
A `~` line without its bound is refused: a line that took its function out
with no bound let any gain in it through. A `~` line is the noise of one
build and allows its bound at every run, so it is no place for a gain.

A line that begins with `+` declares a gain a change means, `+probe,probe:
path GAIN`, GAIN in instructions an operation: in those probes the functions
it matches are judged as if the base had counted that much more. Several on
one function add up, since several changes can lie between the base and the
head; the later ends in ` adds`, and is refused without it, since a step
declared twice is let through twice. For a function held to the difference from one that is gone, GAIN is its
growth past that one's count, not its whole count. BASE_HOT is the list as the base had it, empty where it had none: a `+`
line that is in it too is spent, since the base's count holds the gain, and
allows nothing.

A hot line is matched against each function's canonical name, never
callgrind's as printed: callgrind names a method `<supdb::db::Reader>::f`
and a monomorph with its generic arguments, so a list written as paths
(`supdb::db::Reader::f`) matched as substrings names none of them, and the
first version of this script compared nothing but the probes' own
functions, reached through the closure types in other functions' generic
arguments. The canonical name drops every generic argument list and reads
`<T>::f` and `<T as Tr>::f` as `T::f`; a line matches the name it equals, a name below it
(`T::f::{closure#5}`), or, ending in `::`, every name in the module or type
it opens. A probe in which no line matches a function fails, since a list
that matches nothing passes everything; with SEEN set, the lines that
matched are appended to that file, for cost.sh to name the lines no probe
of a whole run reached: a function inlined into its callers everywhere
today, or one that has gone. The comparison itself is by canonical name
too, a function's monomorphs summed, so that a closure type renamed in a
generic argument -- `part_read_z::<F, read_all::{closure#5}>` becoming
`part_read_z::<F, read_all_in::{closure#5}>` -- is one function on both
sides and not a gain beside a loss.
"""
import os
import re
import sys
from collections import Counter


# The slacks, each the one definition of itself (scripts/cost.sh passes none).
TOGGLE_SLACK = 64  # instructions over a toggled probe's whole run
WHOLE_SLACK = 0.01  # instructions an operation, a probe with no toggle
LIB_SLACK = 2.0  # instructions an operation, and
LIB_REL = 0.05  # of the function's own count, a library's under a toggle


def foreign_file(f):
    """A file no source of the build is in: glibc's (`./malloc/...`), a
    system header's or library's (`/usr/...`), or none (`???`)."""
    return f.startswith(("./", "/usr/", "???"))


# The heap a probe brings in glibc's place (bench/examples/probe_heap), by the probe.
PROBE_HEAP = ("lag0_probe::heap::", "land_probe::heap::", "read_only::heap::")


def workspace_file(f):
    """A file of the workspace: callgrind prints the engine's, the suite's
    and the probe's sources by a path relative to the crate."""
    return not f.startswith(("/", "./", "???"))


def read(path):
    """name -> (instructions, files): a function's rows summed, and the
    files they are attributed to."""
    out = {}
    for line in open(path):
        m = re.match(r"\s*([\d,]+)\s+\(\s*[\d.]+%\)\s+(.*)$", line) or re.match(
            r"\s*([\d,]+)\s+(\S.*)$", line
        )
        if not m or ":" not in m.group(2):
            continue
        file, fn = m.group(2).split(":", 1)
        fn = re.sub(r"\s+\[.*\]$", "", fn.strip())
        n, files = out.get(fn, (0, set()))
        out[fn] = (n + int(m.group(1).replace(",", "")), files | {file.strip()})
    return out


def program_total(path):
    """The listing's PROGRAM TOTALS line, or None where it has none."""
    for line in open(path):
        m = re.match(r"\s*([\d,]+)\s+(?:\(\s*[\d.]+%\)\s+)?PROGRAM TOTALS\s*$", line)
        if m:
            return int(m.group(1).replace(",", ""))
    return None


def strip_generics(s):
    """Every `<...>` that follows a name or `::` taken out: the generic
    arguments. A `<` that opens a name -- `<T>::f`, `<T as Tr>::f` -- stays."""
    out = []
    i, n = 0, len(s)
    while i < n:
        if s[i] == "<" and i > 0 and (s[i - 1].isalnum() or s[i - 1] in "_:"):
            depth = 0
            while i < n:
                if s[i] == "<":
                    depth += 1
                elif s[i] == ">":
                    depth -= 1
                    if depth == 0:
                        break
                i += 1
            i += 1
            continue
        out.append(s[i])
        i += 1
    return "".join(out).replace("::::", "::")


def parts():
    """The files `src/db.rs` takes all of into itself (`use part::*;`, at any
    visibility): a function is the engine's, `supdb::db::f`, whichever of
    them it is in, so that one moved between files is one function on both
    sides."""
    here = os.path.dirname(os.path.abspath(__file__))
    with open(os.path.join(here, "..", "src", "db.rs")) as f:
        return re.findall(r"^(?:pub(?:\(\w+\))? )?use (\w+)::\*;$", f.read(), re.M)


PART = re.compile(r"\bdb::(?:" + "|".join(parts()) + r")::")


def canon(name):
    s = PART.sub("db::", strip_generics(name.strip()).rstrip(":"))
    m = re.match(r"^<([^<> ]+)(?: as [^<>]+)?>::(.*)$", s)
    return m.group(1) + "::" + m.group(2) if m else s


def matches(line, c):
    """Whether hot line `line` (canonical) names canonical function `c`."""
    if line.endswith("::"):
        return c.startswith(line)
    return c == line or c.startswith(line + "::")


OVER = " (over the engine)"


def key(name, own):
    """A function's key: its canonical name, or, for a function outside the
    OWN prefixes that names one of them in its generic arguments, that name
    with OVER after it, so its monomorphs over the engine's types are one
    function and the others another."""
    c = canon(name)
    if own and not c.startswith(own) and any(o in name for o in own):
        return c + OVER
    return c


def by_canon(rows, own=()):
    """A side's counts by key, a function's monomorphs summed, so a generic
    argument renamed between the two builds is the same function; and each
    key's files."""
    counts, files = {}, {}
    for f, (n, fs) in rows.items():
        c = key(f, own)
        counts[c] = counts.get(c, 0) + n
        files[c] = files.get(c, set()) | fs
    return counts, files


# A path, or a library function's monomorphs over the engine's types as `key`
# names them: `<path> (over the engine)`, a slice's type with its spaces ahead
# of it; then instructions an operation.
PRICED = r"((?:<\[[^\]]*\]>)?\S+(?: as \S+)?(?: \(over the engine\))?) +([\d.]+)$"


def raises(path, whole=False):
    """The `+` lines of a list as (probes, path, gain), counted: a line
    written twice is two raises. With `whole`, a line that covers a function an
    earlier one of the same probe covers is refused unless it ends in ` adds`:
    the two are let through together, and one step declared twice is let
    through twice."""
    out = Counter()
    lines = []
    for l in open(path):
        if not l.startswith("+"):
            continue
        m = re.match(r"^\+([\w,]+): +" + PRICED, l.strip().removesuffix(ADDS))
        if m is None:
            print(f"cost: the `+` line `{l.strip()}` is not `+probe,probe: path GAIN`")
            sys.exit(2)
        probes, fn = set(m.group(1).split(",")), norm(m.group(2))
        for was, before, f in lines if whole and not l.strip().endswith(ADDS) else ():
            if probes & was and (matches(f, fn) or matches(fn, f)):
                print(f"cost: the `+` line `{l.strip()}` covers what `{before}` does, and does not end in `{ADDS.strip()}`")
                sys.exit(2)
        lines.append((probes, l.strip(), fn))
        out[m.group(1), fn, float(m.group(3))] += 1
    return out


# What ends a `+` line that is meant to stand on top of an earlier one's gain.
ADDS = " adds"


def renamed(b, h, held, least):
    """The functions of `held` that take the place of one of `held`, new name
    to old: the one function of a type or a module that counts more than
    `least` at the head and nothing at the base, where one alone went; and a
    closure of the one for the same closure of the other. Told from every
    function, since one no line holds may be the one that was renamed."""
    gone, new = {}, {}
    for f in set(b) | set(h):
        side = gone if not h.get(f, 0) else new if not b.get(f, 0) else None
        if side is not None and "::" in f and max(b.get(f, 0), h.get(f, 0)) > least:
            side.setdefault(f.rsplit("::", 1)[0], []).append(f)
    pairs = {
        new[o][0]: gone[o][0] for o in new
        if len(new[o]) == 1 and len(gone.get(o, ())) == 1
    }
    for f, old in list(pairs.items()):
        for c in h:
            was = old + c[len(f):]
            if c.startswith(f + "::") and not b.get(c, 0) and b.get(was, 0) and not h.get(was, 0):
                pairs[c] = was
    return {f: old for f, old in pairs.items() if f in held and old in held}


def norm(l):
    return l if l.endswith("::") else canon(l)


def hot_list(path, name, mode):
    """The hot lines, the lines taken out (the `!` lines, the `@` lines that
    name the probe, and with no toggle those that name none), and the bounds of the `~` lines that
    apply to probe `name` in `mode`: an unscoped `~` line every probe's with
    no toggle, one written `~probe,probe: path BOUND` those probes' alone."""
    lines = [l.strip() for l in open(path) if l.strip() and not l.startswith("#")]
    fns = [norm(l) for l in lines if l[0] not in "!~@+"]
    out = [norm(l[1:]) for l in lines if l[0] == "!"]
    for l in lines:
        if l[0] != "@":
            continue
        m = re.match(r"^@(?:([\w,]+): +)?(\S+)$", l)
        if m is None:
            print(f"cost: the `@` line `{l}` is not `@path` or `@probe,probe: path`")
            sys.exit(2)
        if mode == "whole" if m.group(1) is None else name in m.group(1).split(","):
            out.append(norm(m.group(2)))
    bounds, named = [], set()
    for l in lines:
        if l[0] != "~":
            continue
        m = re.match(r"^~(?:([\w,]+): +)?" + PRICED, l)
        if m is None:
            print(f"cost: the `~` line `{l}` names no bound an operation")
            sys.exit(2)
        probes, fn, bound = m.groups()
        # The larger would hold, and the other's reason be of no count.
        keys = {(p, norm(fn)) for p in (probes or "").split(",")}
        if keys & named:
            print(f"cost: the `~` line `{l}` bounds a function a line above does in the same probe")
            sys.exit(2)
        named |= keys
        if (mode == "whole" if probes is None else name in probes.split(",")):
            bounds.append((norm(fn), float(bound)))
    if not fns:
        print(f"cost: the hot list {path} names no function")
        sys.exit(2)
    return fns, out, bounds


def held(path, hot_path, name):
    """The instructions of a probe with no toggle but those of the functions
    an `@` or a `!` line takes out."""
    rows, _ = by_canon(read(path))
    total = program_total(path)
    if total is None or total != sum(rows.values()):
        print(f"cost: {path} does not sum to its program total")
        sys.exit(2)
    _, out, _ = hot_list(hot_path, name, "whole")
    return sum(n for f, n in rows.items() if not any(matches(o, f) for o in out))


def gone(path, probes):
    """The `~` and `@` lines of a list that name no function of their probes'
    binaries: `probes` is `name=mode=symbols`, the symbols a listing of names
    as nm prints them. A line that names probes is held to each of them that is
    given, and one that names none to any probe counted whole. By the binary
    and not by the count: a wait that never came is in no count."""
    binaries = {}
    for p in probes:
        name, mode, symbols = p.split("=", 2)
        with open(symbols) as f:
            names = [l.rstrip("\n").split(None, 2)[-1] for l in f]
        binaries[name] = mode, {canon(n) for n in names}
    bad = 0
    for l in open(path):
        l = l.strip()
        m = re.match(r"^([~@])(?:([\w,]+): +)?(\S+)", l)
        if m is None:
            continue
        line = norm(m.group(3))
        scoped = m.group(2) is not None
        of = [p for p in m.group(2).split(",") if p in binaries] if scoped else [
            p for p, (mode, *_) in binaries.items() if mode == "whole"
        ]
        # What a shared library holds is in no symbol of the binary's.
        if not of or "::" not in line:
            continue
        has = [any(matches(line, f) for f in binaries[p][1]) for p in of]
        if not (all(has) if scoped else any(has)):
            bad += 1
            print(f"cost: the line `{l}` names no function of {', '.join(p for p, h in zip(of, has) if not h)}")
    return 1 if bad else 0


def main(argv):
    if len(argv) >= 4 and argv[1] == "gone":
        return gone(argv[2], argv[3:])
    if len(argv) == 5 and argv[1] == "held":
        print(held(*argv[2:]))
        return 0
    if len(argv) != 9 or argv[7] not in ("toggle", "whole"):
        print(__doc__)
        return 2
    base, head, ops, hot_path, base_hot, name, mode, own = argv[1:9]
    own = tuple(o for o in own.split(",") if o)
    ops = float(ops)
    hotfns, outfns, bounds = hot_list(hot_path, name, mode)
    fresh, was = raises(hot_path, whole=True), raises(base_hot)
    spent, fresh = fresh & was, fresh - was
    rb, rh = read(base), read(head)
    status = 0
    for side, path, rows in (("base", base, rb), ("head", head, rh)):
        total = program_total(path)
        got = sum(n for n, _ in rows.values())
        if total is None:
            print(f"  PARTIAL: the {side} side's listing has no PROGRAM TOTALS line: {path}")
            status = 1
        elif got != total:
            print(
                f"  PARTIAL: the {side} side's functions sum to {got:,} of its "
                f"{total:,} instructions: a listing cut at a threshold leaves functions out"
            )
            status = 1
    b, fb = by_canon(rb, own if mode == "toggle" else ())
    h, fh = by_canon(rh, own if mode == "toggle" else ())
    files = {f: fb.get(f, set()) | fh.get(f, set()) for f in set(fb) | set(fh)}
    tb, th = sum(b.values()), sum(h.values())
    print(f"== {name} ({mode}): total {tb:,} -> {th:,} ({(th - tb) / ops:+.2f} an op over {ops:,.0f})")
    for side, t in (("base", tb), ("head", th)):
        if t < ops:
            print(f"  EMPTY: the {side} side collected {t:,} instructions over {ops:,.0f} operations")
            status = 1
    fns = set(b) | set(h)
    gain = {f: h.get(f, 0) - b.get(f, 0) for f in fns}
    moved = sorted(((d, f) for f, d in gain.items() if d), key=lambda x: -abs(x[0]))
    print(f"  {len(moved)} functions moved")
    for d, f in moved[:25]:
        print(f"  {d / ops:+9.3f} an op {d:+12,}  {b.get(f, 0):>14,} -> {h.get(f, 0):>14,}  {f}")
    listed = {f for f in fns if any(matches(hf, f) for hf in hotfns)}
    lib = {f for f in fns if f.startswith(PROBE_HEAP) or all(foreign_file(x) for x in files[f])}
    if mode == "toggle":
        exact = fns - lib
    else:
        exact = {
            f for f in fns
            if f.startswith(own) or ("::" not in f and any(workspace_file(x) for x in files[f]))
        }
    exact = {f for f in exact | listed if not any(matches(o, f) for o in outfns)}
    libhot = {f for f in lib - exact if not any(matches(o, f) for o in outfns)} if mode == "toggle" else set()
    seen = sorted({hf for hf in hotfns for f in fns if matches(hf, f)})
    if os.environ.get("SEEN"):
        with open(os.environ["SEEN"], "a") as out:
            out.writelines(hf + "\n" for hf in seen)
    if not listed:
        print(f"  NO HOT: no line of {hot_path} names a function this probe ran")
        status = 1
    slack = TOGGLE_SLACK if mode == "toggle" else WHOLE_SLACK * ops
    # A `~` line's function is held to its own bound, the largest of the
    # lines that name it, in place of the mode's slack, or of the library
    # tests for a library function under a toggle.
    own_bound = {}
    for f in exact | libhot:
        # A bound's line names a library function's monomorphs over the
        # engine's types by the function's own name, or by the key itself.
        bs = [b for line, b in bounds if matches(line, f) or f == line + OVER]
        if bs:
            own_bound[f] = max(bs) * ops
    moved_exact = sum(1 for f in exact if gain[f])
    # What the `+` lines the base has not add up to, a function.
    raised = {}
    for sign, lines in (("spent, the base has it", spent), ("", fresh)):
        for (probes, line, more), n in sorted(lines.items()):
            if name not in probes.split(","):
                continue
            if sign:
                print(f"  declared gain {sign}: {line} {more:g}")
                continue
            for f in exact | libhot:
                if matches(line, f) or f == line + OVER:
                    raised[f] = raised.get(f, 0) + more * ops * n
    print(
        f"  {len(exact)} hot functions ran ({len(exact - listed)} on no line), {moved_exact} of"
        f" them moved, {sum(gain[f] for f in exact) / ops:+.3f} an op between them;"
        f" slack {slack:,.0f} instructions a function over the run,"
        f" {len(own_bound)} functions held to a bound of their own"
    )
    for f in sorted(own_bound):
        if gain[f]:
            print(f"  bound {own_bound[f] / ops:.3f} an op: {f} {gain[f] / ops:+.3f} an op")
    for f in sorted(raised):
        print(f"  declared gain of {raised[f] / ops:g} an op: {f} {gain[f] / ops:+.3f} an op")
    over = {f: gain[f] - raised.get(f, 0) for f in exact | libhot}
    # One in the place of one gone gained what it counts past that one.
    for f, old in sorted(renamed(b, h, exact, slack).items()):
        over[f] += gain[old]
        print(f"  one gone, one new: {old}, {f}, held to the difference, {(gain[f] + gain[old]) / ops:+.3f} an op")
    note = lambda f: (f" (its bound {own_bound[f] / ops:.3f} an op)" if f in own_bound else "") + (
        f" (declared {raised[f] / ops:g} an op)" if f in raised else ""
    )
    bad = sorted(f for f in exact if over[f] > own_bound.get(f, slack))
    for f in bad:
        print(
            f"  HOT GAINED: {f} {gain[f] / ops:+.3f} an op, {gain[f]:+,} over the run"
            + note(f)
        )
    libbad = sorted(
        f for f in libhot
        if (over[f] > own_bound[f] if f in own_bound
            else over[f] > LIB_SLACK * ops and over[f] > LIB_REL * b.get(f, 0))
    )
    for f in libbad:
        print(
            f"  LIBRARY GAINED: {f} {gain[f] / ops:+.3f} an op,"
            f" {gain[f] / max(b.get(f, 0), 1):+.1%} of its count"
            + note(f)
        )
    return 1 if bad or libbad else status


if __name__ == "__main__":
    sys.exit(main(sys.argv))
