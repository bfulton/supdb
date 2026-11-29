#!/usr/bin/env python3
"""A three-way merge of one file from each side's own edit script, for two
sides that removed adjacent blocks (the shape git's merge leaves as one
conflict), held to the hand-off's three checks.

usage: merge3.py BASE OURS THEIRS GITFILE OUT [--hand-dir DIR]

Each side's edits against BASE come from `git diff --no-index --histogram
-U0`. Edits whose base ranges do not overlap are both applied; a removal that
overlaps the other side's edit is slid along its run of equal lines (the
shape that kept a removed function's tail) until it does not. Edits left
overlapping are conflicts, written to OUT with diff3 markers, numbered, and
listed; DIR/N holds a hand resolution of conflict N.

Checks:
  1. every applied region: the region's lines as a multiset are ours +
     theirs - base over the base range the region covers;
  2. the delimiter balance of OUT moves by the sum of the two sides' moves;
  3. OUT's line count is base's plus each side's change, less the changes
     both sides made alike; and git's cleanly merged text (GITFILE outside
     its conflict markers) stands in OUT in order, untouched.
"""
import os
import re
import subprocess
import sys
from collections import Counter


def edits(base, side):
    p = subprocess.run(['git', 'diff', '--no-index', '--histogram', '-U0', '--no-color', base, side],
                       capture_output=True, text=True)
    out = []
    cur = None
    for l in p.stdout.splitlines(keepends=True):
        m = re.match(r'^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@', l)
        if m:
            a, b = int(m.group(1)), int(m.group(2) or '1')
            # -a,0 is an insert after line a; otherwise lines a .. a+b-1.
            a0 = a if b == 0 else a - 1
            cur = [a0, a0 + b, []]
            out.append(cur)
        elif cur is not None and l.startswith('+') and not l.startswith('+++'):
            cur[2].append(l[1:])
    for e in out:
        for i, x in enumerate(e[2]):
            if x.endswith('\\ No newline at end of file\n'):
                e[2][i] = x
    return out


def overlaps(e, f):
    a0, a1, _ = e
    b0, b1, _ = f
    if a0 == a1 and b0 == b1:
        return a0 == b0
    if a0 == a1:
        return b0 < a0 < b1
    if b0 == b1:
        return a0 < b0 < a1
    return a0 < b1 and b0 < a1


def slides(B, e):
    a, b, add = e
    pos = [(a, b)]
    if add or a == b:
        return pos
    x, y = a, b
    while x > 0 and B[x - 1] == B[y - 1]:
        x, y = x - 1, y - 1
        pos.append((x, y))
    x, y = a, b
    while y < len(B) and B[x] == B[y]:
        x, y = x + 1, y + 1
        pos.append((x, y))
    return pos


def balance(lines):
    s = ''.join(lines)
    return {p: s.count(p[0]) - s.count(p[1]) for p in ('()', '[]', '{}')}


def main():
    a = sys.argv[1:]
    fb, fo, ft, fg, fout = a[:5]
    hand_dir = a[a.index('--hand-dir') + 1] if '--hand-dir' in a else None
    B = open(fb).read().splitlines(keepends=True)
    O = open(fo).read().splitlines(keepends=True)
    T = open(ft).read().splitlines(keepends=True)
    G = open(fg).read().splitlines(keepends=True)
    eO, eT = edits(fb, fo), edits(fb, ft)
    # Common edits (the same range, the same lines) are taken once.
    common = [e for e in eO if e in eT]
    eT = [e for e in eT if e not in common]
    eO = [e for e in eO if e not in common]
    for mine, other in ((eO, eT), (eT, eO)):
        for e in mine:
            if any(overlaps(e, f) for f in other):
                for p in slides(B, e):
                    cand = [p[0], p[1], e[2]]
                    if not any(overlaps(cand, f) for f in other):
                        e[0], e[1] = p
                        break
    allx = [(e[0], e[1], e[2], 'O') for e in eO] + [(e[0], e[1], e[2], 'T') for e in eT] + \
           [(e[0], e[1], e[2], 'C') for e in common]
    allx.sort(key=lambda x: (x[0], x[1]))
    # Group overlapping edits into conflicts.
    groups = []
    for x in allx:
        if groups and any(overlaps(list(x[:3]), list(y[:3])) for y in groups[-1]):
            groups[-1].append(x)
        else:
            groups.append([x])
    out = []
    pos = 0
    nconf = 0
    bad = 0
    report = []
    for g in groups:
        lo = min(x[0] for x in g)
        hi = max(x[1] for x in g)
        out += B[pos:lo]
        if len(g) == 1:
            out += g[0][2]
            pos = g[0][1]
            continue
        nconf += 1
        # The conflict's base, ours and theirs over [lo, hi).
        def side(tag):
            r, p = [], lo
            for x in sorted((y for y in g if y[3] in (tag, 'C')), key=lambda y: (y[0], y[1])):
                r += B[p:x[0]] + x[2]
                p = x[1]
            return r + B[p:hi]
        sO, sT, sB = side('O'), side('T'), B[lo:hi]
        hp = os.path.join(hand_dir, str(nconf)) if hand_dir else None
        if hp and os.path.exists(hp):
            R = open(hp).read().splitlines(keepends=True)
            want = Counter(sO)
            want.update(sT)
            want.subtract(sB)
            neg = {k: v for k, v in want.items() if v < 0}
            ok = Counter(R) == +want
            report.append(f'conflict {nconf}: base {lo + 1}-{hi} hand, {len(R)} lines, multiset '
                          f'{"ok" if ok else "DIFFERS (read the hand resolution)"}'
                          + (f', removed by both {neg}' if neg else ''))
            out += R
        else:
            bad += 1
            report.append(f'conflict {nconf}: base {lo + 1}-{hi} ({len(sB)} lines), ours {len(sO)}, theirs {len(sT)}: OPEN')
            out += ['<<<<<<< ours\n'] + sO + ['||||||| base\n'] + sB + ['=======\n'] + sT + ['>>>>>>> theirs\n']
        pos = hi
    out += B[pos:]
    # Check 1, over every region both sides touched: the multiset.
    tot = Counter(O)
    tot.update(T)
    tot.subtract(B)
    for e in common:
        tot.subtract(e[2])
        tot.update(B[e[0]:e[1]])
    diff = (Counter(out) - +tot) + (+tot - Counter(out))
    neg = sum(-v for v in tot.values() if v < 0)
    # Check 2: balance.
    bB, bO, bT, bR = balance(B), balance(O), balance(T), balance(out)
    bC = {k: 0 for k in bB}
    for e in common:
        d = balance(e[2])
        d0 = balance(B[e[0]:e[1]])
        for k in bC:
            bC[k] += d[k] - d0[k]
    # Check 3: lines, and git's clean text in order.
    want_len = len(O) + len(T) - len(B) - sum(len(e[2]) - (e[1] - e[0]) for e in common)
    text, cur, inside = [], [], 0
    for l in G:
        if l.startswith('<<<<<<< '):
            inside = 1
            if cur:
                text.append(cur)
            cur = []
        elif inside and l.startswith('>>>>>>> '):
            inside = 0
        elif not inside:
            cur.append(l)
    if cur:
        text.append(cur)
    j = 0
    order_ok = True
    for t in text:
        n = len(t)
        found = False
        while j + n <= len(out):
            if out[j:j + n] == t:
                found = True
                j += n
                break
            j += 1
        if not found:
            order_ok = False
            break
    for r in report:
        print(r)
    print(f'edits: ours {len(eO)}, theirs {len(eT)}, alike {len(common)}; conflicts {nconf}, open {bad}')
    print(f'check 1: whole file against ours + theirs - base: {sum(diff.values())} lines differ '
          f'({"ok" if not diff else "MISMATCH"}), {neg} lines removed by both')
    for k in bB:
        dO, dT, dR = bO[k] - bB[k], bT[k] - bB[k], bR[k] - bB[k]
        print(f'check 2: balance {k}: ours {dO:+d} theirs {dT:+d} alike {bC[k]:+d} result {dR:+d} '
              f'{"ok" if dR == dO + dT - bC[k] else "MISMATCH"}')
    print(f'check 3: lines {len(out)}, ours + theirs - base - alike {want_len}: '
          f'{"ok" if len(out) == want_len else "MISMATCH"}; git\'s clean text in order: {"ok" if order_ok else "MISMATCH"}')
    open(fout, 'w').write(''.join(out))
    return 1 if bad or diff or not order_ok or len(out) != want_len else 0


if __name__ == '__main__':
    sys.exit(main())
