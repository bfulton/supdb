#!/usr/bin/env python3
"""The lists that only go down, held across a change (scripts/ratchet.sh).

    python3 scripts/ratchet.py ROOT BASE

ROOT is the repository whose tree is checked (its working tree, uncommitted
edits included); BASE a commit of it, and the lists are compared as they
stand at the merge-base of HEAD and BASE. Each list of the REGISTRY is read
into keys and a number a key, a list at a time by what the list is for, and
a key whose number is higher in the tree than at the base -- a key new since
the base counting from zero -- is growth. Growth fails unless the change
declares it in scripts/raises.txt, exactly: list, key, from, to, reason.

Several changes can lie between the base and the tree: main's base is the
last commit its checks passed at. So a key's raise may stand on several
lines, the first from the base's number, each from where the last ended and
the last to the tree's. And a line HEAD's first parent has was held exactly by
the change that made it, against the commit before it; since then the count
may have been lowered, which no line says. So where a key has such a line, its
lines hold if each starts at or under what the ones before it reach from the
base's number, and the tree's is at or under what they all reach.

And a request into a branch that is itself a request into main has two bases,
and one raises.txt for both. Where it lowers a count the branch has raised
and declared, main's base asks for the branch's line to end where the tree
does, and the branch's has nothing raised for it to match. So a line that
takes the place of one of the base's, from the same number, holds where the
tree's number is what it says.

What fails, exit 1, the last line `ratchet: RED`:
  - growth no declaration names;
  - a declaration not at the base that names no growth observed, or names
    one with other numbers (a declaration is matched whole, never in part,
    and a run of them whole);
  - a registered list the base had and the tree lacks, or one neither has;
  - a path the base's registry holds (its scripts/ratchet.py, read by the
    keys of its REGISTRY block) that the tree's REGISTRY does not, whether
    deleted or moved to NOT_HELD: a list is let go of by no change, as it is
    not taken away (a base with no scripts/ratchet.py holds no registry;
    one whose REGISTRY the check cannot read is exit 2);
  - a text file under tests/data (valid UTF-8, no NUL byte: any extension)
    the registry does not name, held or not held, and a NOT_HELD entry for a
    file that is not there.
A list new since the base has nothing to hold yet, and is said so; a
declaration that names such a list has nothing to match and holds nothing
either, so it is printed as not held yet and is no failure: a change whose
base has no lists (a pull request into a line that predates them) and a
push whose before has them read the same raises.txt, and the line that the
second needs must not fail the first. It is spent with the first base that
has it. A list or a declaration file that does not parse, or a base that is
no commit, is exit 2. The verdict prints every raise it let through.

A declaration present at the base, the same line, is spent: it was the
raise of a change already made, and it holds nothing now, so it is printed
as spent and never matched; a change after a merged raise is therefore not
red for it, whether the line stays or goes. Spent lines are removed by any
later change, at will (removing one is never growth); the next change that
edits scripts/raises.txt is the natural one. Lines are counted as a
multiset, so the same raise made again later is a second line.

A key is a string and a number an integer, so a check that holds some other
quantity -- a group of functions held to its net instructions, say -- is a
reader in REGISTRY and its raises lines of the same file, with no second
mechanism.
"""

import os
import re
import subprocess
import sys
from collections import Counter

RAISES = "scripts/raises.txt"


def rows(text, path, least):
    """The data lines of a tab-separated list: (line number, columns)."""
    for n, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        c = line.split("\t")
        if len(c) < least:
            raise ValueError(f"{path} line {n}: fewer than {least} columns: {line}")
        yield n, c


def number(path, n, s):
    try:
        v = int(s)
    except ValueError:
        raise ValueError(f"{path} line {n}: a count that is not a number: {s}")
    if v < 0:
        raise ValueError(f"{path} line {n}: a negative count: {s}")
    return v


def couplings(text, path):
    # file scope token region count stage reason: the wall's gate holds the
    # totals by (file, token, region), so a coupling moved between scopes is
    # no growth, and a total that rises, or a new key, is a new coupling.
    out = Counter()
    for n, c in rows(text, path, 6):
        if c[3] not in ("code", "test"):
            raise ValueError(f"{path} line {n}: a region that is neither code nor test")
        out[f"{c[0]} {c[2]} {c[3]}"] += number(path, n, c[4])
    return out


def door(text, path):
    # kind file scope count reason: each count is an exemption from the
    # door's lint at that place (an allow, a /proc path, threads, code the
    # door's build compiles out). An allow moved to another scope is an
    # allow where there was none, so a key is the whole (kind, file, scope)
    # and a rise in any one of them is growth, whatever fell elsewhere.
    out = {}
    for n, c in rows(text, path, 5):
        if c[0] not in ("allow", "literal", "thread", "cfgout"):
            raise ValueError(f"{path} line {n}: a kind the door does not have: {c[0]}")
        k = f"{c[0]} {c[1]} {c[2]}"
        if k in out:
            raise ValueError(f"{path} line {n}: a key listed twice: {k}")
        out[k] = number(path, n, c[3])
    return out


def door_libc(text, path):
    # name reason: a libc call with a string argument said to touch no file,
    # and so not barred. Each name is one exemption; a new name is growth.
    out = {}
    for n, c in rows(text, path, 2):
        if not c[1].strip():
            raise ValueError(f"{path} line {n}: a name with no reason")
        if c[0] in out:
            raise ValueError(f"{path} line {n}: {c[0]} listed twice")
        out[c[0]] = 1
    return out


def hidden(text, path):
    # item class note: each item the library as it ships carries hidden from
    # its docs. A key is the item; a new one is growth, whatever its class.
    out = {}
    for n, c in rows(text, path, 3):
        k = c[0]
        if k in out:
            raise ValueError(f"{path} line {n}: {c[0]} listed twice")
        out[k] = 1
    return out


def cost_entries(text, path):
    # Type::fn probes | Type::fn - reason: an entry point counted by a probe
    # is held by the cost job; one with a reason in place of a probe is an
    # exemption from it. A key is 1 where the line gives a reason, 0 where
    # it names probes, so a new reason, or a probe given up for one, is
    # growth, and a new entry point with a probe is not.
    out = {}
    for n, c in rows(text, path, 2):
        if c[0] in out:
            raise ValueError(f"{path} line {n}: {c[0]} listed twice")
        if c[1] == "-":
            if len(c) < 3 or not c[2].strip():
                raise ValueError(f"{path} line {n}: {c[0]} gives no reason")
            out[c[0]] = 1
        else:
            out[c[0]] = 0
    return out


UNREACHED_KINDS = (
    "untested",
    "failure",
    "defect",
    "platform",
    "switch",
    "arm",
    "diagnostic",
    "compiler",
    "race",
)


def unreached(text, path):
    # file function count kind reason: a function's lines the test group's
    # run reaches none of. A key is (file, function), so lines moved to
    # another function are lines unreached where there were none; a kind is
    # one the list's head names, and every kind but "untested" gives its
    # reason.
    out = {}
    for n, c in rows(text, path, 4):
        k = f"{c[0]} {c[1]}"
        if k in out:
            raise ValueError(f"{path} line {n}: a function listed twice: {k}")
        if c[3] not in UNREACHED_KINDS:
            raise ValueError(f"{path} line {n}: a kind the list does not have: {c[3]}")
        if c[3] != "untested" and (len(c) < 5 or not c[4].strip()):
            raise ValueError(f"{path} line {n}: {k} is {c[3]} and gives no reason")
        out[k] = number(path, n, c[2])
    return out


def sleeps(text, path):
    # file scope count reason: the sleeps a test keeps, by the scope they
    # lie in, each with why no count can stand in for it. A key is (file,
    # scope), so a sleep moved to another function is a new one.
    out = {}
    for n, c in rows(text, path, 4):
        k = f"{c[0]} {c[1]}"
        if k in out:
            raise ValueError(f"{path} line {n}: a scope listed twice: {k}")
        if not c[3].strip():
            raise ValueError(f"{path} line {n}: {k} gives no reason")
        out[k] = number(path, n, c[2])
    return out


def cost_hot(text, path):
    # What scripts/cost-diff.py lets a function off, a key a probe: taken out
    # (`!`, `@`), one; under a bound of its own (`~`), the bound in
    # ten-thousandths of an instruction, a whole number as every count here.
    # A `+` line is a declaration itself, and is spent as one of raises.txt's.
    out = {}
    for n, l in enumerate(text.splitlines(), 1):
        if l[:1] not in ("!", "@", "~"):
            continue
        m = re.match(r"(.)(?:([\w,]+): +)?(.+?)(?: +(\d+)(?:\.(\d{1,4}))?)?$", l.rstrip())
        if (m[4] is None) == (m[1] == "~"):
            raise ValueError(f"{path} line {n}: no path, or no bound of four places at most: {l}")
        least = int(m[4] + (m[5] or "").ljust(4, "0")) if m[4] else 1
        for p in (m[2] or "").split(","):
            k = m[1] + (p and p + ": ") + m[3]
            out[k] = max(out.get(k, 0), least)
    return out


# Every list that only goes down: its path, how a line's key and number are
# read, and why it is held.
REGISTRY = {
    "scripts/cost-hot.txt": (
        cost_hot,
        "the cost job (scripts/cost-diff.py): each function taken out of the count or given a bound can gain unseen",
    ),
    "tests/data/couplings.txt": (
        couplings,
        "the wall (tests/source.rs): each coupling between the forms and the encryption modules is the owner's to raise",
    ),
    "tests/data/door.txt": (
        door,
        "the door (tests/source.rs): each place the door's lint is silenced, or cannot reach, is an exemption",
    ),
    "tests/data/door-libc.txt": (
        door_libc,
        "the door (tests/source.rs): each libc call with a string left unbarred is an exemption",
    ),
    "tests/data/cost-entries.txt": (
        cost_entries,
        "the cost job (tests/source.rs, scripts/cost.sh): each entry point with a reason in place of a probe is uncounted",
    ),
    "tests/data/hidden.txt": (
        hidden,
        "the hidden set (tests/source.rs): each item the library as it ships carries hidden from its docs",
    ),
    "tests/data/sleeps.txt": (
        sleeps,
        "the sleeps (tests/source.rs): each sleep a test keeps is a wait no count stands in for",
    ),
    "tests/data/unreached.txt": (
        unreached,
        "the cover group (scripts/cover.sh): each line of the engine's no test reaches is one a test is owed",
    ),
}

# Text files under tests/data that are no list held here, each with why.
NOT_HELD = {
    "tests/data/v0.1.0/files-cipher/expected.txt": "what a store v0.1.0 wrote holds, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/files-cipher/store/LOCK": "a store v0.1.0 wrote, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/files-clear/expected.txt": "what a store v0.1.0 wrote holds, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/files-clear/store/LOCK": "a store v0.1.0 wrote, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/gen.rs": "the program that wrote the v0.1.0 stores (tests/v010.rs); no list",
    "tests/data/v0.1.0/make.sh": "the script that rebuilds the v0.1.0 stores (tests/v010.rs); no list",
    "tests/data/v0.1.0/onefile-cipher/expected.txt": "what a store v0.1.0 wrote holds, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/onefile-cipher/store/LOCK": "a store v0.1.0 wrote, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/onefile-clear/expected.txt": "what a store v0.1.0 wrote holds, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/onefile-clear/store/LOCK": "a store v0.1.0 wrote, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/pending/cipher/LOCK": "a store v0.1.0 wrote, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/pending/clear/LOCK": "a store v0.1.0 wrote, read by tests/v010.rs; no list",
    "tests/data/v0.1.0/pending/clear/direct-00000001.tmp": "a store v0.1.0 wrote, read by tests/v010.rs; no list",
    "tests/data/v4/COMMIT": "the commit whose engine wrote the format-4 and 5 stores (tests/v4.rs); no list",
    "tests/data/v4/files-clean/expected.txt": "what a store of format 4 or 5 holds, read by tests/v4.rs and scripts/layout.py; no list",
    "tests/data/v4/files-clean/segments.txt": "what each segment of a store of format 4 holds, read by tests/v4.rs, web/fixture.test.mjs and scripts/layout.py; no list",
    "tests/data/v4/files-clean/store/LOCK": "a store of format 4 or 5, read by tests/v4.rs; no list",
    "tests/data/v4/files-crashed/expected.txt": "what a store of format 4 or 5 holds, read by tests/v4.rs and scripts/layout.py; no list",
    "tests/data/v4/files-crashed/segments.txt": "what each segment of a store of format 4 holds, read by tests/v4.rs, web/fixture.test.mjs and scripts/layout.py; no list",
    "tests/data/v4/files-crashed/store/LOCK": "a store of format 4 or 5, read by tests/v4.rs; no list",
    "tests/data/v4/gen.rs": "the program that writes the format-4 and 5 stores (tests/v4.rs); no list",
    "tests/data/v4/make.sh": "the script that rebuilds the format-4 and 5 stores (tests/v4.rs); no list",
    "tests/data/v4/onefile-clean/expected.txt": "what a store of format 4 or 5 holds, read by tests/v4.rs and scripts/layout.py; no list",
    "tests/data/v4/onefile-clean/store/LOCK": "a store of format 4 or 5, read by tests/v4.rs; no list",
    "tests/data/v4/onefile-crashed/expected.txt": "what a store of format 4 or 5 holds, read by tests/v4.rs and scripts/layout.py; no list",
    "tests/data/v4/onefile-crashed/store/LOCK": "a store of format 4 or 5, read by tests/v4.rs; no list",
    "tests/data/v4/runs-named/expected.txt": "what a store of format 4 holds, read by tests/v4.rs and scripts/layout.py; no list",
    "tests/data/v4/runs-named/store/LOCK": "a store of format 4, read by tests/v4.rs; no list",
    "tests/data/v4/runs-noted/expected.txt": "what a store of format 4 holds, read by tests/v4.rs and scripts/layout.py; no list",
    "tests/data/v4/runs-noted/store/LOCK": "a store of format 4, read by tests/v4.rs; no list",
    "tests/data/v4/runs-noted/store/cov-0000000000000007-0000000000000013": "a store of format 4, read by tests/v4.rs; no list",
    "tests/data/v4/runs-unread/expected.txt": "what a store of format 4 holds, read by tests/v4.rs and scripts/layout.py; no list",
    "tests/data/v4/runs-unread/store/LOCK": "a store of format 4, read by tests/v4.rs; no list",
}


def git(root, *args):
    return subprocess.run(["git", "-C", root, *args], capture_output=True, text=True)


def at_base(root, base, path):
    r = git(root, "cat-file", "-e", f"{base}:{path}")
    if r.returncode != 0:
        return None
    r = git(root, "show", f"{base}:{path}")
    if r.returncode != 0:
        raise ValueError(f"{path} at {base}: {r.stderr.strip()}")
    return r.stdout


def in_tree(root, path):
    p = os.path.join(root, path)
    if not os.path.isfile(p):
        return None
    with open(p, encoding="utf-8") as f:
        return f.read()


def text_files(root, top="tests/data"):
    out = []
    for d, _, fs in os.walk(os.path.join(root, top)):
        for f in fs:
            p = os.path.join(d, f)
            with open(p, "rb") as h:
                b = h.read()
            if b"\0" in b:
                continue
            try:
                b.decode("utf-8")
            except UnicodeDecodeError:
                continue
            out.append(os.path.relpath(p, root).replace(os.sep, "/"))
    return sorted(out)


def declarations(text):
    """(list, key, from, to, reason) lines of scripts/raises.txt."""
    out = []
    for n, c in rows(text or "", RAISES, 5):
        lst, key, a, b, why = c[0], c[1], c[2], c[3], "\t".join(c[4:])
        if lst not in REGISTRY:
            raise ValueError(f"{RAISES} line {n}: {lst} is no list of the registry")
        a, b = number(RAISES, n, a), number(RAISES, n, b)
        if b <= a:
            raise ValueError(f"{RAISES} line {n}: from {a} to {b} is no raise")
        if not why.strip():
            raise ValueError(f"{RAISES} line {n}: a raise with no reason")
        out.append((lst, key, a, b, why))
    return out


REGISTRY_FILE = "scripts/ratchet.py"


def registered(text, where):
    """The paths a registry holds, read off a ratchet.py's text: the keys
    of its `REGISTRY = {` block, one `    "path": (` line each. A change that
    takes a path out of the tree's REGISTRY is read against the base's
    with this, so it is held to reading the tree's own file as REGISTRY
    is (main)."""
    m = re.search(r"^REGISTRY = \{\n(.*?)^\}", text, re.S | re.M)
    if not m:
        raise ValueError(f"{REGISTRY_FILE} at {where} has no REGISTRY the check can read")
    return set(re.findall(r'^    "([^"]+)": \($', m.group(1), re.M))


def leads(lines, start, end, lowered):
    """Whether a key's raises, sorted, lead from `start` to `end`: each from
    where the last ended, or, with `lowered`, from anywhere at or under what
    they have reached, the end under it too."""
    at = start
    for d in lines:
        if d[2] > at if lowered else d[2] != at:
            return False
        at = max(at, d[3])
    return at >= end if lowered else at == end


def main(root, base):
    r = git(root, "merge-base", "HEAD", base)
    if r.returncode != 0:
        print(f"ratchet: no merge-base of HEAD and '{base}': {r.stderr.strip()}")
        return 2
    mb = r.stdout.strip()
    print(f"ratchet: the lists at {mb} (the merge-base of HEAD and {base}) against the tree")
    red = []
    with open(__file__, encoding="utf-8") as h:
        if registered(h.read(), "the tree") != set(REGISTRY):
            raise ValueError(f"{REGISTRY_FILE}: the registry's reader (registered) does not read this file's REGISTRY as Python does")
    held = at_base(root, mb, REGISTRY_FILE)
    # A file the base held as no list is new as one: what it had grown by then
    # nothing asked of it.
    listed = set(REGISTRY) if held is None else registered(held, "the base")
    if held is not None:
        for p in sorted(listed - set(REGISTRY)):
            red.append(f"{p}: the base's registry ({REGISTRY_FILE}) holds it and the tree's does not: a list that only goes down is not let go of, by NOT_HELD or by deleting its entry")
    for f in text_files(root):
        if f not in REGISTRY and f not in NOT_HELD:
            red.append(f"{f}: a text file under tests/data the registry (scripts/ratchet.py) does not name: register it with how its growth is read, or say in NOT_HELD why it is no list")
    for f in NOT_HELD:
        if in_tree(root, f) is None:
            red.append(f"{f}: NOT_HELD names a file the tree does not have")
    growth = {}
    now = {}
    new = set()
    for path, (read, _why) in sorted(REGISTRY.items()):
        t, b = in_tree(root, path), at_base(root, mb, path)
        if t is None and b is None:
            red.append(f"{path}: registered, and neither the base nor the tree has it")
            continue
        if t is None:
            red.append(f"{path}: the base has it and the tree does not: a list that only goes down is not taken away")
            continue
        tv = read(t, path)
        if b is None or path not in listed:
            print(f"  {path}: new since the base, nothing to hold yet ({len(tv)} keys)")
            new.add(path)
            continue
        bv = read(b, path)
        up = 0
        for k, n in sorted(tv.items()):
            now[(path, k)] = n
            if n > bv.get(k, 0):
                growth[(path, k, bv.get(k, 0), n)] = None
                up += 1
        print(f"  {path}: held, {len(bv)} keys at the base, {len(tv)} in the tree, {up} raised")
    tree_d = Counter(declarations(in_tree(root, RAISES)))
    base_d = Counter(declarations(at_base(root, mb, RAISES)))
    fresh = tree_d - base_d
    gone = base_d - tree_d
    for d in sorted((tree_d & base_d).elements()):
        print(f"  spent (at the base): {d[0]} {d[1]} {d[2]} -> {d[3]}")
    let = []
    before = set(declarations(at_base(root, "HEAD^1", RAISES)))
    for key in sorted({d[:2] for d in fresh if d[0] not in new}):
        lines = sorted((d for d in fresh.elements() if d[:2] == key), key=lambda d: d[2:4])
        seen = [g for g in growth if g[:2] == key]
        start, end = seen[0][2:] if seen else (None, None)
        run = len(lines) > 1 and seen and leads(lines, start, end, False)
        if not run and any(d in before for d in lines):
            if not seen:
                tv, bv = (REGISTRY[key[0]][0](t, key[0]).get(key[1], 0)
                          for t in (in_tree(root, key[0]), at_base(root, mb, key[0])))
                start, end = bv, tv
            run = leads(lines, start, end, True)
        if run:
            for g in seen:
                growth[g] = "; ".join(d[4] for d in lines)
            let += lines
            fresh -= Counter(lines)
    for d in sorted(fresh.elements()):
        g = (d[0], d[1], d[2], d[3])
        if d[0] in new:
            print(f"  not held yet (its list is new since the base): {d[0]} {d[1]} {d[2]} -> {d[3]}")
            continue
        if g in growth and growth[g] is None:
            growth[g] = d[4]
            let.append(d)
            continue
        seen = [x for x in growth if x[0] == d[0] and x[1] == d[1]]
        if not seen and d[3] == now.get(d[:2]) and any(b[:3] == d[:3] for b in gone):
            print(f"  said again (in place of a line of the base's): {d[0]} {d[1]} {d[2]} -> {d[3]}")
            continue
        what = f"; observed {seen[0][2]} -> {seen[0][3]}" if seen else "; nothing observed"
        red.append(f"{RAISES}: declares {d[0]} {d[1]} {d[2]} -> {d[3]}, which matches no raise{what}")
    for g, why in sorted(growth.items(), key=lambda x: x[0]):
        if why is None:
            red.append(f"{g[0]}: {g[1]}: {g[2]} -> {g[3]}, a raise {RAISES} does not declare (list, key, from, to, reason)")
    for d in let:
        print(f"ratchet: raise let through: {d[0]} {d[1]} {d[2]} -> {d[3]}: {d[4]}")
    for e in red:
        print(f"ratchet: {e}")
    print("ratchet: RED" if red else "ratchet: green")
    return 1 if red else 0


if __name__ == "__main__":
    if len(sys.argv) != 3:
        print("usage: ratchet.py ROOT BASE")
        sys.exit(2)
    try:
        sys.exit(main(sys.argv[1], sys.argv[2]))
    except (ValueError, UnicodeDecodeError) as e:
        print(f"ratchet: {e}")
        print("ratchet: RED")
        sys.exit(2)
