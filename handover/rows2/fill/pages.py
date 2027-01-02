#!/usr/bin/env python3
"""pages.py: every figure the documents outside ROADMAP.md quote from the result rows, computed again.

    python3 pages.py SHORT [LIMITED]

SHORT is the commit of the rows in memory and of the long rows, LIMITED the commit of the rows under a memory limit where it is
another. For each passage it prints

    ## <title> [file:line]
    the sentences as the document has them now, each figure in <<...>>
    under each figure what the text says, what the rows give, and the cell
    then every size and both kinds of keys the sentence speaks of

The sentences are read from the documents as the script runs and found by their words: one that is not there, or a figure its sentence
no longer holds, is said with !!, and its cells are printed all the same. A cell the rows lack prints as "missing" and ends nothing.
Where a sentence speaks of the newest row of a shape, or of a count this run's rows cannot say, the newest committed row that has it is
read, of whatever commit, and named. A passage of no row is held to naming its command and its commit.

How a cell reads:  0.52 (0.45-0.61) ~0.53
    0.52         the median of one arm's rounds over the median of the other's, above 1 where the first arm is the better: a rate is
                 first over second, a latency, a time or bytes second over first
    (0.45-0.61)  the lowest and the highest of the rounds' own ratios, a round against the same round
    ~0.53        the geometric mean of the rounds' ratios, which is how `bench cells` and the README average
The documents use both: a figure is held to each, and the line under it says which one it is.

It writes nothing and changes nothing. rows.py loads the rows."""
import glob
import json
import math
import os
import re
import statistics as st
import sys
import textwrap
import traceback

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from rows import BENCH, RATE, Rows, faster_arm  # noqa: E402

ROOT = '/home/user/supdb/'
MEAS, DESIGN, README = 'docs/measurements.md', 'docs/design.md', 'README.md'
ARMS, BREADME, BDESIGN = 'bench/ARMS.md', 'bench/README.md', 'bench/DESIGN.md'

LADDER = [10_000, 30_000, 100_000, 300_000, 1_000_000, 3_000_000]
BIG = [3_000_000, 10_000_000]
M1, M3, M10 = 1_000_000, 3_000_000, 10_000_000
G1, G125 = 2**30, 5 * 2**28
REC = 116  # the bytes of a key and a value in the suite's shape
MIXES = 'ABCDEF'
NOSCAN = 'ABCDF'

R = None


def ours(R_, k='n', b=0):
    """Supdb's arm beside FASTER in these rows, the oldest rows' too."""
    return faster_arm(R_, k, b) or ('supdb-heldnoframes' if 'supdb-heldnoframes' in R_.arms(k, b) else None)


RESULT = []  # (title, file:line, figure, text, rows, verdict, cell)
LOUD = []  # every !! line
MISSING = []  # every cell the rows lack
COVERED = {}  # (file, line a block starts at) to the parts of it the passages gave


# ---------------------------------------------------------------- the documents


def loud(line):
    LOUD.append(line)
    print(f'  !! {line}')


class Block:
    """A paragraph, a list item or a table: its lines joined by single spaces, with the line each part came from."""

    def __init__(self, path, start, lines, printed):
        self.path, self.start, self.lines, self.printed = path, start, lines, printed
        self.text, self.at = '', []
        for i, line in enumerate(lines):
            s = line.strip()
            if self.text:
                self.text += ' '
            self.at.append((len(self.text), start + i))
            self.text += s

    def line(self, offset):
        return max((o, n) for o, n in self.at if o <= offset)[1]


class Doc:
    def __init__(self, path):
        self.path = path
        self.raw = open(ROOT + path, encoding='utf-8').read().split('\n')
        self.blocks = []
        cur, start, printed = [], 0, False
        for i, line in enumerate(self.raw + ['']):
            new = re.match(r'\s*(?:[-*]|\d+\.) ', line) and not line.startswith('|')
            if cur and (not line.strip() or new):
                self.blocks.append(Block(path, start, cur, printed))
                cur = []
            if line.startswith('<!-- printed:'):
                printed = True
            if line.startswith('<!-- /printed'):
                printed = False
            if line.strip():
                if not cur:
                    start = i + 1
                cur.append(line)

    def find(self, words, after=0):
        hit = [b for b in self.blocks if b.start >= after and words in b.text]
        return hit[0] if hit else None

    def section(self, heading):
        """The blocks under a heading, up to the next of its level or above."""
        level = len(heading) - len(heading.lstrip('#'))
        out, inside = [], False
        for b in self.blocks:
            m = re.match(r'(#+) ', b.text)
            if m and inside and len(m.group(1)) <= level:
                break
            if inside:
                out.append(b)
            if b.text == heading:
                inside = True
        return out if inside else None


DOCS = {}


def doc(path):
    if path not in DOCS:
        DOCS[path] = Doc(path)
    return DOCS[path]


ENDS = re.compile(r'(?<=[.!?])(?:["”)*_`]*)\s+(?=[A-Z`*\[("“]|supdb|\d)|(?<=[.!?][")”`*])\s+(?=[A-Z`*\[("“]|supdb)')


def starts(text):
    """Where each sentence of a block begins."""
    return [0] + [m.end() for m in ENDS.finditer(text)]


# What a passage that stands on its own has marked: any quantity outside a code span.
QUANTITY = re.compile(r'(?<![\w.$-])(?!7763)\d+(?:,\d{3})*(?:\.\d+)?x?(?:[-–]\d+(?:,\d{3})*(?:\.\d+)?)?(?:x|%)?(?![\w`])'
                      r'|\b(?:about |some )?(?:half|a third|a tenth|a fifth|three tenths|four fifths|two thirds|a few of)\b')


def wrap(text, by='    '):
    for line in textwrap.wrap(text, 158, break_long_words=False, break_on_hyphens=False):
        print(by + line)


class passage:
    """One passage: its heading and sentences as it opens, the figures under them from its body, and whatever goes wrong in the body
    said and ended there."""

    def __init__(self, title, path, first, last=None, figs=None, whole=False, generic=False, after=0):
        self.title, self.path, self.first, self.last = title, path, first, last or first
        self.figs, self.whole, self.generic, self.after = figs or {}, whole, generic, after
        self.got, self.marked, self.at = {}, [], path + ':?'

    def __enter__(self):
        b = doc(self.path).find(self.first, self.after)
        print()
        if not b:
            print(f'## {self.title} [{self.path}:?]')
            loud(f'NOT FOUND in {self.path}: no sentence has the words "{self.first}"')
            return self
        s0 = b.text.index(self.first)
        e0 = b.text.find(self.last, s0)
        if e0 < 0:
            e0 = b.text.find(self.last)
        cut = starts(b.text) + [len(b.text)]
        if e0 < 0:
            e0, short = len(b.text) - 1, True
        else:
            short = False
        lo = 0 if self.whole else max(c for c in cut if c <= s0)
        hi = len(b.text) if self.whole else min(c for c in cut if c >= e0 + (1 if short else len(self.last)))
        COVERED.setdefault((b.path, b.start), []).append((lo, hi))
        text = b.text[lo:hi].rstrip()
        self.at = f'{self.path}:{b.line(lo)}'
        print(f'## {self.title} [{self.at}]')
        if short:
            loud(f'the passage no longer has the words "{self.last}": the rest of its paragraph is given')
        spans = []
        for name, pat in self.figs.items():
            m = re.search(pat, text)
            if m:
                self.got[name] = m.groups()
                spans += [m.span(i + 1) for i in range(len(m.groups())) if m.group(i + 1) is not None]
        if self.generic:
            code = [m.span() for m in re.finditer(r'`[^`]*`|\]\([^)]*\)', text)]
            for m in QUANTITY.finditer(text):
                if not any(a <= m.start() < z for a, z in code):
                    spans.append(m.span())
        out, at = '', 0
        for a, z in sorted(set(spans)):
            if a < at:
                continue
            out += text[at:a] + '<<' + text[a:z] + '>>'
            self.marked.append(text[a:z])
            at = z
        wrap(out + text[at:])
        for name in self.figs:
            if name not in self.got:
                loud(f'{self.path}:{b.line(lo)}: the passage no longer says /{self.figs[name]}/')
        return self

    def __exit__(self, kind, e, tb):
        if e is not None and isinstance(e, Exception):
            loud(f'the figures of "{self.title}" stopped here: {kind.__name__}: {e}')
            for line in traceback.format_tb(tb)[-2:]:
                print('       ' + line.strip().replace('\n', ' | '))
            return True
        return False

    def said(self, name, i=0):
        g = self.got.get(name)
        return g[i] if g and i < len(g) else None

    def number(self, name, i, cell, what, also=None):
        """A figure of the text beside the cell it is."""
        txt = self.said(name, i)
        v = agrees(txt, cell)
        self.out(txt, what, cell.show(True) if also is None else cell.show(True) + also, v, cell.name())

    def words(self, name, holds, rows, what='', cell=''):
        """Words of the text that a count or an order of the rows holds to."""
        txt = self.said(name)
        v = 'no cell' if holds is None else 'HOLDS' if holds else 'DOES NOT HOLD'
        self.out(txt, what, rows, v, cell)

    def out(self, txt, what, rows, v, cell=''):
        print(f'  <<{txt if txt is not None else "?"}>> {what}'.rstrip())
        print(f'      the rows give: {rows}')
        print(f'      {v}')
        if cell:
            print(f'      the cell: {cell}')
        RESULT.append((self.title, self.at, what, txt, rows, v, cell))


# ---------------------------------------------------------------- the cells


def num(x):
    if x is None:
        return '-'
    a = abs(x)
    if a and a < 0.1:
        return f'{x:.3f}'
    return f'{x:.2f}' if a < 10 else f'{x:.1f}' if a < 100 else f'{x:,.0f}'


def gmean(xs):
    return math.exp(sum(math.log(x) for x in xs) / len(xs))


def under(b):
    return 'in memory' if not b else f'under {b / 2**30:g} GiB'


KEYNAME = {'n': 'numbers', 'i': 'ids'}


RATES = {'beside-10k': 10_000, 'beside-30k': 30_000, 'beside-100k': 100_000}  # the updates a second offered (bench/src/run.rs, `BESIDE_RATES`)


class Cell:
    """One arm over another in one cell, above 1 where the first is the better; of this run's rows, or of `rows`."""

    def __init__(self, a, c, w, q, size, k='n', b=0, rows=None):
        self.a, self.c, self.w, self.q, self.size, self.k, self.b = a, c, w, q, size, k, b
        self.ok, self.mm, self.gm, self.rr, self.file, self.paired, self.took = False, None, None, [], None, True, None
        rows = rows or R
        t = rows.both(a, c, w, q, size, k, b) if a and c else None
        if t:
            x, y, self.file = t
            self.paired = len(x) == len(y)
            if w in RATES:
                self.took = [all(u >= 0.95 * RATES[w] for u in rows.v(arm, w, 'updates_per_s', size, k, b, self.file) or [] if u is not None) for arm in (a, c)]
            up = RATE(q)
            self.rr = [(u / v if up else v / u) for u, v in zip(x, y) if u and v]
            mx, my = [u for u in x if u is not None], [v for v in y if v is not None]
            if self.rr and st.median(mx) and st.median(my):
                self.mm = st.median(mx) / st.median(my) if up else st.median(my) / st.median(mx)
                self.gm, self.ok = gmean(self.rr), True
        if not self.ok:
            MISSING.append(self.name())

    def name(self):
        return f'{self.a} over {self.c}, {self.w}:{self.q}, {self.size:,} {KEYNAME[self.k]}, {under(self.b)}'

    def show(self, rounds=False):
        if not self.ok:
            return 'missing'
        s = f'{num(self.mm)} ({num(min(self.rr))}-{num(max(self.rr))}) ~{num(self.gm)}'
        if rounds:
            s += f', {len(self.rr)} rounds' + (': ' + ', '.join(num(x) for x in self.rr) if len(self.rr) <= 7 else '')
        return s

    def standing(self):
        """The suite's verdict (`cells::standing`)."""
        if not self.ok:
            return None
        if self.took and not all(self.took):  # a cell at an offered rate goes to the arm that held it, and to neither where neither did
            return 'won' if self.took[0] else 'lost' if self.took[1] else None
        if not self.paired:  # a rep left out is not named in the samples: no rounds, and no verdict
            return None
        if self.gm > 1.05:
            return 'won' if min(self.rr) >= 0.95 else 'mixed win'
        if 1 / self.gm > 1.05:
            return 'lost' if min(1 / x for x in self.rr) >= 0.95 else 'mixed loss'
        return 'level'


class Amount:
    """One arm's own quantity: its median, and its lowest and highest round."""

    def __init__(self, a, w, q, size, k='n', b=0, by=1.0, file=None):
        self.a, self.w, self.q, self.size, self.k, self.b = a, w, q, size, k, b
        x = [s / by for s in (R.v(a, w, q, size, k, b, file) or []) if s is not None] if a else []
        self.ok, self.rr = bool(x), x
        self.mm = st.median(x) if x else None
        self.gm = None
        if not self.ok:
            MISSING.append(self.name())

    def name(self):
        return f'{self.a}, {self.w}:{self.q}, {self.size:,} {KEYNAME[self.k]}, {under(self.b)}'

    def show(self, rounds=False):
        if not self.ok:
            return 'missing'
        s = f'{num(self.mm)} ({num(min(self.rr))}-{num(max(self.rr))})'
        return s + (f', {len(self.rr)} rounds' if rounds else '')


def rounds_to(txt, x):
    """Whether x is the text's figure at the text's own digits."""
    d = len(txt.split('.')[1]) if '.' in txt else 0
    return x is not None and abs(x - float(txt)) <= 0.5 * 10**-d + 1e-9


def agrees(txt, cell):
    if txt is None:
        return 'the text has no such figure now'
    if not cell.ok:
        return 'no cell to hold it to'
    txt = txt.rstrip('x').replace(',', '')
    how = [n for n, x in (('the median over the median', cell.mm), ('the mean of the rounds (~)', cell.gm)) if rounds_to(txt, x)]
    if isinstance(cell, Amount):
        return 'MATCH' if how else 'DIFFERS'
    if how:
        other = '' if len(how) == 2 else ', not ' + ('the mean of the rounds (~)' if 'over' in how[0] else 'the median over the median')
        return 'MATCH: ' + ' and '.join(how) + other
    return 'DIFFERS, either way of reading'


def arm_of(a, k, b):
    return a(R, k, b) if callable(a) else a


def grid(a, c, wqs, sizes, bounds=(0,), keys='ni', verdict=False):
    """Every cell of some quantities: a line a quantity, a limit and a kind of keys, a column a size."""
    w0 = 24 + (12 if verdict else 0)
    print('      ' + f'{"first arm over second; median (rounds) ~mean":<52}' + ''.join(f'{z:>{w0},}' for z in sizes))
    last = None
    for b in bounds:
        for k in keys:
            x, y = arm_of(a, k, b), arm_of(c, k, b)
            head = f'{x} over {y}, {under(b)}, {KEYNAME[k]}'
            if head != last:
                print(f'      {head}')
                last = head
            for w, q in wqs:
                cs = [Cell(x, y, w, q, z, k, b) for z in sizes]
                show = [(c_.show() + (' ' + (c_.standing() or '') if verdict else '')) for c_ in cs]
                print('        ' + f'{w + ":" + q:<50}' + ''.join(f'{s:>{w0}}' for s in show))


def amounts(arms, wqs, sizes, bounds=(0,), keys='ni', by=None):
    """Every arm's own quantity the same way; `by` gives what a size is divided by."""
    print('      ' + f'{"median (lowest round-highest round)":<86}' + ''.join(f'{z:>34,}' if z >= M10 else f'{z:>20,}' for z in sizes))
    for b in bounds:
        for k in keys:
            for a in arms:
                x = arm_of(a, k, b)
                for w, q in wqs:
                    cs = [Amount(x, w, q, z, k, b, by(z, b) if by else 1.0) for z in sizes]
                    print('      ' + f'{x}, {w}:{q}, {KEYNAME[k]}, {under(b)}'.ljust(86) + ''.join(f'{c.show():>34}' if c.size >= M10 else f'{c.show():>20}' for c in cs))


def counts(arms, w, q, sizes, bounds=(0,), keys='ni'):
    """Of a count a pass records of itself, in how many rounds it was not zero, and its median."""
    print('      ' + f'{"rounds in which it was not zero, of the rounds; its median":<78}' + ''.join(f'{z:>16,}' for z in sizes))
    for b in bounds:
        for k in keys:
            for a in arms:
                x = arm_of(a, k, b)
                out = []
                for z in sizes:
                    v = R.v(x, w, q, z, k, b) if x else None
                    if v is None:
                        MISSING.append(f'{x}, {w}:{q}, {z:,} {KEYNAME[k]}, {under(b)}')
                    out.append('missing' if v is None else f'{sum(1 for s in v if s)} of {len(v)}; {num(st.median(v))}')
                print('      ' + f'{x}, {w}:{q}, {KEYNAME[k]}, {under(b)}'.ljust(78) + ''.join(f'{s:>16}' for s in out))


def note(text):
    for i, line in enumerate(textwrap.wrap(text, 150, break_long_words=False, break_on_hyphens=False)):
        print(('    * ' if not i else '      ') + line)


HEADS = []


def heads():
    """The head of every committed row of every commit: what the sentences about "the committed rows" are held to."""
    if not HEADS:
        for p in glob.glob(BENCH + 'runs/**/*.json', recursive=True):
            try:
                t = open(p, encoding='utf-8').read()
            except OSError:
                continue
            g = lambda pat: (re.search(pat, t) or [None, None])[1]  # noqa: B023,E731
            utc = g(r'"utc":\s*"([^"]+)"')
            if not utc:
                continue
            HEADS.append({'path': p[len(BENCH):], 'scale': p[len(BENCH) + 5:].split('/')[0], 'utc': utc, 'rustc': g(r'"rustc":\s*"([^"]+)"'),
                          'bound': int(g(r'"mem_limit_bytes":\s*(\d+)') or 0), 'ids': '"Ids"' in t,
                          'sizes': sorted({int(x) for x in re.findall(r'"size":\s*(\d+)', t)}),
                          'compress': float(g(r'"compress":\s*([\d.]+)') or 0.5), 'arms': set(re.findall(r'"arm":\s*"([^"]+)"', t)), 'inline': 'inline_bytes' in t})
        HEADS.sort(key=lambda h: h['utc'])
    return HEADS


def only(path):
    """One committed file as rows of its own; `path` under bench/."""
    r, rows = json.load(open(BENCH + path)), Rows('-' * 7)
    k, b = 'i' if r.get('keys') == 'Ids' else 'n', r['machine'].get('mem_limit_bytes') or 0
    for m in r['measurements']:
        rows.d[(k, b, m.get('size'), m['arm'], m['workload'], m['quantity'])] = {BENCH + path: m['samples']}
    return rows


def newest(k, b, size, *arms_):
    """The newest committed file of a shape that holds these arms, of whatever commit: its path under bench/, or None."""
    got = [h['path'] for h in heads() if h['scale'] == ('ooc' if b else 'full') and h['ids'] == (k == 'i') and h['bound'] == b and size in h['sizes'] and set(arms_) <= h['arms']]
    return got[-1] if got else None


def kills():
    """(file, arm, what) of every pass a limit killed in the rows of this run."""
    out = []
    for p, r in R.rows:
        for f in ('killed', 'memory_killed'):
            for x in r.get(f) or []:
                out.append((p[len(BENCH):], f, x))
    return out


READS = [('read', f'reads_per_s_{n}t') for n in (1, 2, 3)]
ABSENT = [('read-absent', f'reads_per_s_{n}t') for n in (1, 2, 3)]
SCANS = [('scan', 'entries_per_s')] + [('scan', f'entries_per_s_{n}t') for n in (2, 3)]
AFTER = [('scan-mixed', f'entries_per_s_{n}t') for n in (2, 3)]
ADJ = [(f'mix100-{x}', 'ops_per_s') for x in NOSCAN]
SCR = [(f'mix100s-{x}', 'ops_per_s') for x in NOSCAN]
YCSB = [(f'ycsb1-{x}', 'ops_per_s') for x in NOSCAN]
THREADED = [(w, f'ops_per_s_{n}t') for w in ('threads-A', 'threads-A-uniform', 'threads-RMW', 'threads-RMW-uniform') for n in (1, 2, 3)]
LAG = [('scan-lag', f'entries_per_s_upd{p}pct') for p in (0, 1, 10, 100)]
LOADS = [('load', 'ops_per_s'), ('load-shuffled', 'ops_per_s')]


def thread(n):
    return f'{n} thread' + ('s' if n > 1 else '')


# The lines of the table beside FASTER: as the document names them, now or once it is filled from the rows.
TABLE = [('Ordered load', 'load', 'ops_per_s'), ('Shuffled load', 'load-shuffled', 'ops_per_s'),
         ('Ordered load, commit p99', 'load', 'commit_p99_us'), ('Shuffled load, commit p99', 'load-shuffled', 'commit_p99_us')]
TABLE += [(f'Point reads, {thread(n)}', 'read', f'reads_per_s_{n}t') for n in (1, 2, 3)]
TABLE += [(f'Absent keys, {thread(n)}', 'read-absent', f'reads_per_s_{n}t') for n in (1, 2, 3)]
TABLE += [('Point read p99', 'read-latency', 'p99_us'), ('Point reads, cold caches', 'read-cold', 'reads_per_s')]
TABLE += [(f'Mix {x}, hot keys adjacent', f'mix100-{x}', 'ops_per_s') for x in NOSCAN] + [(f'Mix {x}', f'mix100s-{x}', 'ops_per_s') for x in NOSCAN]
TABLE += [(f'YCSB {x}, a commit an operation', f'ycsb1-{x}', 'ops_per_s') for x in NOSCAN]
TABLE += [('Updates of 1% of the keys at once', 'scan-lag', 'updates_per_s_upd1pct'), ('of 10%', 'scan-lag', 'updates_per_s_upd10pct'),
          ('of every key', 'scan-lag', 'updates_per_s_upd100pct')]
TABLE += [(f'Reads beside {n},000 updates a second', f'beside-{n}k', 'reads_per_s') for n in (10, 30, 100)]
TABLE += [('Reads beside a full rewrite', 'beside-rewrite', 'reads_per_s'), ('The rewrite beside them', 'beside-rewrite', 'updates_per_s')]
ALIAS = {'Updates of 1% of the keys, then scans': 'Updates of 1% of the keys at once'}


# ---------------------------------------------------------------- docs/measurements.md


def beside_faster():
    d = doc(MEAS)
    head = '### Beside FASTER in memory'
    sec = d.section(head)
    if not sec:
        print(f'\n## Beside FASTER in memory [{MEAS}:?]')
        loud(f'NOT FOUND in {MEAS}: the heading "{head}"')
        sec = []
    at = sec[0].start if sec else 0
    held = ours(R, 'n') or ours(R, 'i')
    files = {k: R.file(held, z, k) for k in 'ni' for z in (M1,)}
    files3 = {k: R.file(held, M3, k) for k in 'ni'}

    with passage('Beside FASTER in memory: what the table is of', MEAS, 'over `faster` on one thread but where a row says more', whole=True, after=at,
                 figs={'arm': r'^`(supdb-held\w+)` over `faster`', 'of': r'(the two sittings of a pairing)'}) as p:
        p.words('arm', p.said('arm') == held if held else None, f'the rows hold {held or "no arm of ours"} beside faster', 'the arm')
        mine = {(path, k): r for (k, b, z, a, w, q), by in R.d.items() if not b and a == held and held for path in by for p_, r in R.rows if p_ == path}
        p.out(p.said('of'), 'what each cell is', '; '.join(f'{path[len(BENCH) + 5:]} is of {reps_of(r)} rounds over {KEYNAME[k]}, in {len(r.get("resumptions") or []) + 1} sitting(s)'
                                                          for (path, k), r in sorted(mine.items(), key=lambda x: x[0])) or 'no row', 'stands on its own')
        print('      the rows that hold the two arms: ' + '; '.join(f'{KEYNAME[k]} {f.get(k)}' for f in (files, files3) for k in 'ni'))
        note('The table of today is a pairing and stands on its own. To fill it from the rows, this sentence takes the arm, "the median of seven '
             'rounds over the median of seven, numbered keys / random ids", and the command under the table gives way to the rows\' names.')

    table = next((b for b in sec if b.text.startswith('| |')), None)
    print(f'\n## Beside FASTER in memory: the table [{MEAS}:{table.start if table else "?"}]')
    text = {}
    if table:
        COVERED[(MEAS, table.start)] = [(0, len(table.text))]
        cells = [[c.strip() for c in line.strip().strip('|').split('|')] for line in table.lines]
        sizes = [int(re.sub(r'\D', '', c)) for c in cells[0][1:]]
        for row in cells[2:]:
            text[ALIAS.get(row[0], row[0])] = dict(zip(sizes, row[1:]))
        unknown = [r for r in text if r not in {t[0] for t in TABLE}]
        for r in unknown:
            loud(f'{MEAS}:{table.start}: no cell is known for the line "{r}"')
    else:
        loud(f'NOT FOUND in {MEAS}: the table under "{head}"')
    print('    the text stands on its own (a pairing, its command and commits under it) and is to be replaced by the rows; beside each line of it, the rows')
    print(f'    {held} over faster, in memory; a latency is turned, so above 1 is always ours ahead')
    print('      ' + f'{"":<40}{"":<10}' + ''.join(f'{z:>24,}' for z in LADDER))
    tally, inside, outside = {}, 0, []
    for name, w, q in TABLE:
        t = text.get(name)
        if t is not None:
            print(f'      {name:<40}{"text":<10}' + ''.join(f'{"<<" + t[z] + ">>" if z in t else "":>24}' for z in LADDER))
        out = {}
        for k in 'ni':
            cs = [Cell(held, 'faster', w, q, z, k) for z in LADDER]
            out[k] = cs
            print(f'      {name if t is None and k == "n" else "":<40}{KEYNAME[k]:<10}' + ''.join(f'{c.show():>24}' for c in cs))
            for c in cs:
                if c.ok:
                    s = tally.setdefault((c.size, k), [0, 0, 0])
                    s[0 if c.mm > 1.05 else 2 if c.mm < 0.95 else 1] += 1
        if t is not None:
            apart = []
            for z, said in t.items():
                lo, hi = (float(x) for x in (re.split(r'[–-]', said) * 2)[:2]) if re.match(r'^[\d.]+([–-][\d.]+)?$', said) else (None, None)
                c = out['n'][LADDER.index(z)] if z in LADDER else None
                if lo is not None and c and c.ok and (hi < min(c.rr) or lo > max(c.rr)):
                    apart.append(f'{z:,}')
                inside += bool(lo is not None and c and c.ok) and not (hi < min(c.rr) or lo > max(c.rr))
            say = '; '.join(f'{KEYNAME[k]} ' + ' | '.join('%.2f (%.2f-%.2f)' % (c.mm, min(c.rr), max(c.rr)) if c.ok else 'missing' for c in (out[k][LADDER.index(z)] for z in t if z in LADDER))
                            for k in 'ni')
            outside += [f'{name} at {z}' for z in apart]
            RESULT.append(('Beside FASTER in memory: the table', f'{MEAS}:{table.start}', name, ' | '.join(t.values()), say, 'stands on its own', f'{held} over faster, {w}:{q}, in memory'))
            if apart:
                print(f'      {"":<40}the pairing lies outside the rows\' rounds at {", ".join(apart)} numbered keys')
    if text:
        print(f'    of the cells the text has, {inside} touch the rounds of the rows\' own numbered cell' + (f'; outside it: {", ".join(outside)}' if outside else ', every one'))
    print('    cells ahead by over 5%, within it, and behind by over 5%, medians over medians, of the lines above:')
    for k in 'ni':
        print(f'      {KEYNAME[k]:<10}' + '; '.join(f'{z:,}: {"/".join(map(str, tally[(z, k)]))}' for z in LADDER if (z, k) in tally))

    print('\n    the table from the rows, to paste (numbered keys / random ids):\n')
    cols = [10_000, 100_000, M1, M3]
    print('| | ' + ' | '.join(f'{z:,}' + (' keys' if z == cols[0] else '') for z in cols) + ' |')
    print('|---' * (len(cols) + 1) + '|')
    total = [0, 0, 0]
    for name, w, q in TABLE:
        row = []
        for z in cols:
            pair = [Cell(held, 'faster', w, q, z, k) for k in 'ni']
            row.append(' / '.join('%.2f' % c.mm if c.ok else '-' for c in pair))
            for c in pair:
                if c.ok:
                    total[0 if c.mm > 1.05 else 2 if c.mm < 0.95 else 1] += 1
        print(f'| {name} | ' + ' | '.join(row) + ' |')
    print(f'\n    ahead in {total[0]} of its cells, within a twentieth in {total[1]}, behind in {total[2]}')
    print('    from ' + ', '.join(sorted({f for f in list(files.values()) + list(files3.values()) if f})))
    note('The label "Updates of 1% of the keys, then scans" turns with the rows: from ebb47759e the arm beside FASTER scans behind the last burst alone, '
         'so the three lines are bursts at once, one behind the other.')

    with passage('Beside FASTER in memory: the command', MEAS, 'load,read,read-threaded,read-cold,mixes,mixes-scrambled`', whole=True, after=at, generic=True) as p:
        stands(p, 'the table of today: goes with it, for the names of the rows')

    with passage('Beside FASTER in memory: the clock of its shuffled load', MEAS, 'stops the clock of its shuffled load', whole=True, after=at,
                 figs={'merge': r'(with a merge still running)'}) as p:
        got, rows = where_it_stopped('supdb-heldinplace', 'shuffled_merge_in_flight')
        p.words('merge', any(s for v in got.values() for s in v) if got else None, f'supdb-heldinplace, {rows}: {rounds_of(got) or "nothing"}', 'the arm of the table')
        got, rows = where_it_stopped('supdb-heldnoframes', 'shuffled_merge_in_flight')
        print(f'      the arm that stood beside FASTER before it, supdb-heldnoframes, which commits a batch whole, {rows}: {rounds_of(got) or "nothing"}')
        note(NOT_TOLD)
        note('This paragraph goes once the table is of supdb-heldpartinplace, whose clock has that work inside.')
        counts([ours], 'bound-start', 'shuffled_merge_in_flight', LADDER)
        counts([ours], 'bound-start', 'shuffled_settle_us', LADDER)

    for words, title in (('**The size of a page.**', 'the size of a page'), ('**A get from cold caches.**', 'a get from cold caches'),
                         ('A read that found its partition in fewer instructions', 'a get from cold caches, the trial'),
                         ("The suite's pass writes a key out before each get", "a get from cold caches, the suite's pass"),
                         ('**Updates between scans.**', 'updates between scans'), ('**The mixes.**', 'the mixes'),
                         ('What is left to FASTER is instructions', 'what is left to FASTER')):
        with passage(f'Beside FASTER in memory: {title}', MEAS, words, whole=True, after=at, generic=True) as p:
            stands(p)
            if 'between scans' in title:
                note('Its "by the table\'s pairing" has nothing to point at once the table is of rows: name the command there '
                     '(--passes load,lag). And from ebb47759e the suite\'s rounds of updates beside FASTER have no scans between them.')


# What a code span has that is a command which measures.
COMMAND = re.compile(r'\b(?:pair|ooc|duet)\.sh\b|\bbench (?:ab|run)\b|\bexamples/\w|\bvalgrind\b|\bperf (?:stat|record)\b|\bpair_builds\.py\b|\bcold_curve\b|--(?:passes|arms|reps) ')


def named(text):
    """The commands and the commits a text has in its code spans."""
    code = re.findall(r'`([^`]*)`', text)
    return [c for c in code if COMMAND.search(c)], [c[:9] for c in code if re.fullmatch(r'[0-9a-f]{7,40}', c) and re.search(r'\d', c)]


def linked(b):
    """The sections a block links: [(file, heading, text)]."""
    out = []
    for path, anchor in re.findall(r'\]\(([^)#\s]*)#([\w-]+)\)', b.text):
        path = os.path.normpath(os.path.join(os.path.dirname(b.path), path)) if path else b.path
        for h in doc(path).blocks if os.path.exists(ROOT + path) else []:
            head = h.text.lstrip('# ')
            if h.text.startswith('#') and re.sub(r'[^\w\- ]', '', head.lower()).replace(' ', '-') == anchor:
                out.append((path, head, ' '.join(x.text for x in doc(path).section(h.text))))
    return out


def around(b):
    """The rest of the section a block stands in."""
    rest, here = [], False
    for x in doc(b.path).blocks:
        if x.text.startswith('#'):
            if here:
                break
            rest = []
        elif x is b:
            here = True
        else:
            rest.append(x.text)
    return ' '.join(rest)


def origin(p):
    """Whether a passage of no row names the command and the commit its figures are of, in its own paragraph or in a section it links: the verdict, and
    where each stands or that it does not."""
    b = doc(p.path).find(p.first, p.after)
    if not b:
        return 'the text has no such figure now', 'the passage is not there'
    places = [('in its paragraph', b.text)] + [(f'in {path}, "{head}", which it links', text) for path, head, text in linked(b)]
    cmd, sha = (next(((where, got[i][0]) for where, text in places for got in [named(text)] if got[i]), None) for i in (0, 1))
    lack = [what for what, x in (('COMMAND', cmd), ('COMMIT', sha)) if not x]
    say = '; '.join(f'its {what} is {x[0]}: `{textwrap.shorten(x[1], 90, placeholder=" ...")}`' for what, x in (('command', cmd), ('commit', sha)) if x)
    if not lack:
        return 'stands on its own', say
    near = named(around(b))
    rest = '; '.join(f'the other {what} of its section: ' + (', '.join(f'`{textwrap.shorten(c, 70, placeholder=" ...")}`' for c in dict.fromkeys(got)) or 'none') for what, got in (('commands', near[0]), ('commits', near[1])) if what[:-1].upper() in lack)
    return 'NAMES NO ' + ' AND NO '.join(lack), (say + '; ' if say else '') + rest


def stands(p, why=''):
    """A passage of no row: where it names its command and its commit, or that it names one of them nowhere. Nothing is computed."""
    v, say = origin(p)
    if v.startswith('NAMES') and not p.marked:
        v, say = 'no figure', f'the passage holds none; {say}'
    print(f'  {v}' + (f' ({why})' if why else '') + f': {say}; nothing is computed')
    RESULT.append((p.title, p.at, 'the whole passage' if not why else why, '; '.join(p.marked), say, v, ''))


def random_ids():
    k, b, z = 'i', G125, M10
    lm = 'lmdb-nordahead'
    with passage('Beside LMDB over random ids', MEAS, 'In the newest row of ten million ids', 'under 1 and 1.25 GiB', figs={
            'newest': r'In (the newest row of ten million ids under 1\.25 GiB)',
            'file': r'\(`(bench/runs/ooc/[\w.-]+\.json)`\)',
            'reads': r'point reads alone run at (\d+\.\d+), (\d+\.\d+) and (\d+\.\d+) of',
            'scans': r'scans alone at (\d+\.\d+), (\d+\.\d+) and (\d+\.\d+)',
            'c': r'Mix C with adjacent hot keys is (level on average and behind in two rounds of three)',
            'mixes': r'(every other mix is ahead)',
            'after': r'(so are the threaded scans after the mixes)',
            'behind': r'the pass after a full rewrite is (behind), at',
            'full': r'behind, at (\d+\.\d+) and (\d+\.\d+) under 1 and 1\.25 GiB'}) as p:
        new = newest(k, b, z, 'supdb', lm)
        f = R.file('supdb', z, k, b)
        said = p.said('file')
        p.words('newest', bool(new) and said == f'bench/{new}', f'the newest committed row of that shape is bench/{new or "none"}', 'the row')
        p.words('file', None if not f else said == 'bench/' + f, f'this run reads bench/{f}' if f else 'these rows hold no ten million ids under 1.25 GiB', 'its name')
        top = only(new) if new else None  # the sentence speaks of the newest row of the shape, whatever this run reads
        print(f'      the figures of ten million ids under this are of bench/{new or "no row"}')
        for i, n in enumerate((1, 2, 3)):
            p.number('reads', i, Cell('supdb', lm, 'read', f'reads_per_s_{n}t', z, k, b, top), f'point reads alone, {thread(n)}')
        for i, (w, q) in enumerate(SCANS):
            p.number('scans', i, Cell('supdb', lm, w, q, z, k, b, top), f'scans alone, {thread(i + 1)}')
        c = Cell('supdb', lm, 'mix100-C', 'ops_per_s', z, k, b, top)
        p.words('c', c.ok and 0.95 <= c.gm <= 1.05 and sum(x < 1 for x in c.rr) == 2 if c.ok else None,
                c.show(True) + (f'; behind in {sum(x < 1 for x in c.rr)} of {len(c.rr)}, by over 5% in {sum(x < .95 for x in c.rr)}; the suite\'s word: {c.standing()}' if c.ok else ''),
                'mix C, hot keys adjacent', c.name())
        others = [Cell('supdb', lm, f'{fam}-{x}', 'ops_per_s', z, k, b, top) for fam in ('mix100', 'mix100s') for x in MIXES if (fam, x) != ('mix100', 'C')]
        have = [c for c in others if c.ok]
        p.words('mixes', all(min(c.rr) > 1 for c in have) if have else None,
                ', '.join(f'{c.w} {c.show()}' for c in others), 'every other mix')
        after = [Cell('supdb', lm, w, q, z, k, b, top) for w, q in AFTER]
        p.words('after', all(c.mm > 1 and c.gm > 1 for c in after) if all(c.ok for c in after) else None, ', '.join(f'{c.q[-2:]} {c.show(True)}' for c in after),
                'the threaded scans after the mixes')
        last = []
        for i, bb in enumerate((G1, G125)):  # of the newest committed row of each shape, as the paragraph's first figures are and the roadmap's are
            path = newest('i', bb, M3, 'supdb', lm)
            c = Cell('supdb', lm, 'scan-lag', 'entries_per_s_upd100pct', M3, 'i', bb, only(path) if path else None)
            last.append(c)
            p.number('full', i, c, f'the pass after a full rewrite, three million ids {under(bb)}, in the newest committed row of that shape, bench/{path}')
            if R.file('supdb', M3, 'i', bb) not in (path, None):
                print(f'      the row this run reads is older, bench/{R.file("supdb", M3, "i", bb)}: {Cell("supdb", lm, "scan-lag", "entries_per_s_upd100pct", M3, "i", bb).show(True)}')
        p.words('behind', all(c.mm < 1 and c.gm < 1 for c in last) if all(c.ok for c in last) else None,
                '; '.join(f'{under(c.b)} {num(c.mm)} by the medians and {num(c.gm)} by the mean of the rounds, {c.standing()}' if c.ok else f'{under(c.b)} missing' for c in last), 'behind by both readings')
        note('This paragraph reads two ways: its reads and scans are the mean of the rounds (~), its full rewrite the median over the median. '
             'Under three rounds the two can stand far apart: fill all of it one way.')
        mixes = [(f'{fam}-{x}', 'ops_per_s') for fam in ('mix100', 'mix100s') for x in MIXES]
        grid('supdb', lm, READS + SCANS + mixes + AFTER + LAG, BIG, (G1, G125), 'ni', verdict=True)
    with passage('Beside LMDB over random ids: under 1.5 GiB', MEAS, 'With a bound of 1.5 GiB', 'swapped, at', figs={
            'none': r'With a bound of 1\.5 GiB, (which no row of ids holds)', 'scan': r'the one-thread scan pass read (\S+ and \S+),',
            'after': r'the threaded scans after the mixes (\S+) and', 'c': r'the scrambled C (\S+ and \S+?)\. '}) as p:
        have = [h['path'] for h in heads() if h['ids'] and h['bound'] == 3 * 2**29]
        p.words('none', not have, f'committed rows of ids under 1.5 GiB: {", ".join(have) or "none"}', 'the rows there are')
        stands(p, 'its other three figures')


# ---------------------------------------------------------------- docs/design.md

DISK = ('load', 'bytes_on_disk_per_byte')
DEV = ('load', 'device_bytes_per_byte')
DEVS = ('load-shuffled', 'device_bytes_per_byte')


def design():
    ks = [('supdb', DISK, z, k, 0) for z in LADDER for k in 'ni']

    def kept():
        have = [Amount(a, w, q, z, k, b) for a, (w, q), z, k, b in ks]
        got = [c.mm for c in have if c.ok]
        return (min(got), max(got)) if got else (None, None)

    with passage("Amplification's table: bytes kept a byte live", DESIGN, '| bytes kept a byte live |', whole=True,
                 figs={'kept': r'\| bytes kept a byte live \| (\d\.\d to \d\.\d); a compact copy more'}) as p:
        lo, hi = kept()
        t = p.said('kept')
        p.words('kept', None if lo is None or not t else [round(lo, 1), round(hi, 1)] == [float(x) for x in t.split(' to ')],
                f'{num(lo)} to {num(hi)}, over every size and both kinds of keys in memory', 'supdb on disk, a byte of keys and values')
        amounts(['supdb'], [DISK], LADDER)
        amounts(['supdb'], [DISK], BIG, (G1, G125))
        note('Under a limit the forms built ahead stand beside the raw files, the "compact copy more".')

    d = doc(DESIGN)
    b = next((b for b in d.blocks if '| written to the device |' in b.text and '| kept on disk |' in b.text), None)
    print(f'\n## Measured beside the table [{DESIGN}:{b.start if b else "?"}]')
    if not b:
        loud(f'NOT FOUND in {DESIGN}: the table with the lines "written to the device" and "kept on disk"')
    else:
        COVERED[(DESIGN, b.start)] = [(0, len(b.text))]
        lead = d.find('Measured beside the table')
        if lead:
            COVERED[(DESIGN, lead.start)] = [(0, len(lead.text))]
            wrap(lead.text)
        what = {'written to the device': DEV, 'the same, loaded in a random order': DEVS, 'kept on disk': DISK}
        col = [('Supdb', 'supdb'), ('LMDB', 'lmdb'), ('RocksDB', 'rocksdb-tuned')]
        for line in b.lines:
            c = [x.strip() for x in line.strip().strip('|').split('|')]
            if c[0] not in what:
                print('    ' + line)
                continue
            print('    | ' + c[0] + ' | ' + ' | '.join(f'<<{x}>>' for x in c[1:]) + ' |')
        for line in b.lines:
            c = [x.strip() for x in line.strip().strip('|').split('|')]
            if c[0] in what:
                for txt, (name, arm) in zip(c[1:], col):
                    a = Amount(arm, *what[c[0]], M3, 'n', 0)
                    v = agrees(txt, a)
                    print(f'  <<{txt}>> {c[0]}, {name}\n      the rows give: {a.show(True)}\n      {v}\n      the cell: {a.name()}')
                    RESULT.append(('Measured beside the table', f'{DESIGN}:{b.start}', f'{c[0]}, {name}', txt, a.show(), v, a.name()))
        rows = d.find('<!-- rows: bench/runs/full/')
        f = R.file('supdb', M3, 'n', 0)
        said = re.search(r'<!-- rows: (\S+) -->', rows.text) if rows else None
        print(f'  <<{said.group(1) if said else "?"}>> the row named under it\n      this run reads {"bench/" + f if f else "no such row"}')
        RESULT.append(('Measured beside the table', f'{DESIGN}:{rows.start if rows else "?"}', 'the row named', said and said.group(1), f and 'bench/' + f,
                       'no cell' if not f else 'HOLDS' if said and said.group(1) == 'bench/' + f else 'DIFFERS', 'the row of three million numbered keys in memory that has supdb'))
        note('RocksDB here is rocksdb-tuned, which writes its memtable out at the end of a load. The arm that stands for RocksDB in the README keeps it (rocksdb-tuned-memtable).')
        amounts(['supdb', 'lmdb', 'rocksdb-tuned', 'rocksdb-tuned-memtable'], [DEV, DEVS, DISK], LADDER)

    with passage('The write amplification, measured and by the model', DESIGN, 'at three million keys the table above measures', figs={
            'measured': r'the table above measures (\d+\.\d+)', 'model': r'the model gives (\d+\.\d+)'}) as p:
        p.number('measured', 0, Amount('supdb', *DEVS, M3, 'n', 0), 'a shuffled load of three million numbered keys')
        mt = 32 * 2**20
        model = 3 + M3 * REC / (4 * mt)
        t = p.said('model')
        p.words('model', t is not None and rounds_to(t, model), f'{model:.2f} = 3 + D/(4 M_t), D three million records of {REC} bytes and M_t 32 MiB: arithmetic, of no row', 'the model')
        amounts(['supdb'], [DEVS], LADDER)
    with passage('The device\'s bytes beside RocksDB\'s', DESIGN, "count the device's bytes to three million keys", generic=True) as p:
        stands(p, 'the pairings it links, docs/measurements.md, Bytes the device writes beside RocksDB, at ed701d3a')
        print('      the same cells in these rows, Supdb\'s bytes as a multiple of rocksdb-tuned\'s:')
        for w, name in (('load', 'an ordered load'), ('load-shuffled', 'a shuffled load'), ('beside-rewrite', 'every key updated once')):
            for k in 'ni':
                t = {z: R.raw('supdb', 'rocksdb-tuned', w, 'device_bytes_per_byte', z, k) for z in LADDER}
                print(f'        {name}, {KEYNAME[k]}: ' + ', '.join(f'{z:,} ' + ('missing' if not v else f'{num(v[0])} ({num(v[1])}-{num(v[2])})') for z, v in t.items()))
    with passage('The model past 9 GiB', DESIGN, 'Past about 9 GiB the table stands still', generic=True):
        print('  arithmetic of the model, of no row; nothing is computed')
    with passage('Space', DESIGN, 'A partition takes', figs={
            'kept': r'A partition takes (\d\.\d to \d\.\d) times its key and value bytes', 'by': r'the engine reckons by (\d\.\d)'}) as p:
        lo, hi = kept()
        t = p.said('kept')
        p.words('kept', None if lo is None or not t else [round(lo, 1), round(hi, 1)] == [float(x) for x in t.split(' to ')],
                f'{num(lo)} to {num(hi)}, over every size and both kinds of keys in memory (the cells are under the table of costs above)', 'supdb on disk, a byte of keys and values')
        print('  <<1.4>> is the engine\'s constant DATA_PER_FILE, of no row')


# ---------------------------------------------------------------- README.md


def readme():
    with passage('README: where FASTER is faster', README, 'For point reads and updates with no scans', 'level in reads alone', figs={
            'from': r'from (about a million keys) FASTER', 'mixes': r'(in most mixes of the two)', 'beside': r'(beside a steady writer)',
            'reads': r'(level in reads alone)'}) as p:
        held = ours(R, 'n') or ours(R, 'i')
        mixes = ADJ + SCR
        steady = [(f'beside-{n}k', 'reads_per_s') for n in (10, 30, 100)]

        def tally(wqs, z):
            cs = [Cell(held, 'faster', w, q, z, k) for w, q in wqs for k in 'ni']
            cs = [c for c in cs if c.ok]
            return cs, sum(c.standing() in ('lost', 'mixed loss') for c in cs), sum(c.standing() in ('won', 'mixed win') for c in cs)

        cold, late = [('read-cold', 'reads_per_s')], [('read-latency', 'p99_us')]
        kinds = (('a hundred writes a commit', mixes), ('a commit an operation', YCSB), ('of both sorts', mixes + YCSB), ('steady', steady), ('reads', READS),
                 ('threads', THREADED), ('cold', cold), ('absent', ABSENT), ('late', late))
        by = {z: {n: tally(w, z) for n, w in kinds} for z in LADDER}
        line = lambda n: ', '.join(f'{by[z][n][1]} behind and {by[z][n][2]} ahead of {len(by[z][n][0])} at {z:,}' for z in LADDER)  # noqa: E731
        most = lambda z, n: len(by[z][n][0]) and by[z][n][1] * 2 > len(by[z][n][0])  # noqa: E731
        ok = bool(by[M1]['of both sorts'][0]) and bool(by[M3]['of both sorts'][0])
        p.words('from', most(M1, 'of both sorts') and most(M3, 'of both sorts') and not most(300_000, 'of both sorts') if ok else None,
                'Supdb by the suite\'s rule, the mixes of both sorts: ' + line('of both sorts'), 'where FASTER passes it')
        p.words('mixes', all(most(z, n) for z in (M1, M3) for n in ('a hundred writes a commit', 'a commit an operation')) if ok else None,
                '; '.join(f'{n}: {line(n)}' for n in ('a hundred writes a commit', 'a commit an operation')), 'the mixes of reads and updates')
        print(f'      beside them A and read-modify-writes on one, two and three threads (threads-A, -A-uniform, -RMW, -RMW-uniform), not counted above: {line("threads")}')
        p.words('beside', most(M1, 'steady') and most(M3, 'steady') if ok else None, 'reads beside 10,000, 30,000 and 100,000 updates a second: ' + line('steady'), 'beside a steady writer')
        level = [c for z in (M1, M3) for c in by[z]['reads'][0]]
        p.words('reads', not any(c.standing() in ('won', 'lost') for c in level) if level else None,
                'at a million and three million: ' + ', '.join(f'{c.size // M1}M {KEYNAME[c.k]} {c.q[-2:]} {num(c.mm)} ~{num(c.gm)} {c.standing()}' for c in level) + '; ' + line('reads'),
                'reads alone, of keys that are there, one after another from warm caches')
        for n, what in (('cold', 'reads alone from cold caches (read-cold)'), ('absent', 'reads alone of absent keys'), ('late', "a read's p99 alone (read-latency)")):
            cs = [c for z in (M1, M3) for c in by[z][n][0]]
            p.words('reads', not any(c.standing() == 'lost' for c in cs) if cs else None,
                    'at a million and three million: ' + ', '.join(f'{c.size // M1}M {KEYNAME[c.k]}{" " + c.q[-2:] if n == "absent" else ""} {num(c.mm)} ~{num(c.gm)} {c.standing()}' for c in cs),
                    what + ', level or ahead')
        grid(ours, 'faster', READS + ABSENT + late + cold + mixes + YCSB + THREADED + steady
             + [(f'beside-{n}k', x) for n in (10, 30, 100) for x in ('p50_us', 'p99_us')], LADDER)
    with passage('README: several times the size of memory', README, 'Where a store is several times the size of memory',
                 figs={'a': r'(about as fast as LMDB\'s)', 'b': r'(a tenth slower on one thread)'}) as p:
        stands(p, 'the table it links, docs/measurements.md, Beside LMDB and RocksDB at four times the bound')
    with passage('README: in a container', README, 'In a container with less memory than the records take',
                 figs={'a': r'(at four fifths of what they take)', 'b': r'(a few of the runs measured were killed)'}) as p:
        stands(p, 'what it links, docs/measurements.md, A store loaded beside scans in a container')
    with passage('README: random writes past 10 GiB', README, 'For random writes into a store well past 10 GiB', figs={'a': r'(well past 10 GiB)'}):
        print("  of the design's model, of no row; nothing is computed")
    with passage('README: the overview of its results', README, '![Supdb, LMDB and RocksDB from', figs={'sizes': r'(from ten thousand to a million keys)'}) as p:
        cap = caption('docs/figures/full/latest/full-overview.svg', ' · ')
        full = [h for h in heads() if h['scale'] == 'full' and not h['ids'] and len(h['sizes']) >= 5 and {'supdb', 'lmdb'} <= h['arms']]
        p.words('sizes', bool(full) and full[-1]['sizes'][0] == 10_000 and full[-1]['sizes'][-1] == M1,
                f'the newest full row of numbered keys with a ladder is {full[-1]["path"] if full else "none"}, sizes {full[-1]["sizes"] if full else "-"}', 'the sizes drawn')
        print(f'      the figure is drawn by figures.sh; it says of itself: {cap}')
    with passage('README: no row raises inline_bytes', README, '`Options::inline_bytes` raises that limit', figs={'none': r'(no row measures it raised)'}) as p:
        odd = [h['path'] for h in heads() if h['inline'] or any('inline' in a for a in h['arms'])]
        p.words('none', not odd if heads() else None, f'of the {len(heads())} committed rows, those that name inline_bytes or an arm for it: {", ".join(odd) or "none"}', 'every committed row')


def caption(path, has):
    try:
        s = open(ROOT + path, encoding='utf-8').read()
    except OSError:
        return f'{path} is not there'
    t = [re.sub('<[^>]+>', '', x) for x in re.findall(r'<text[^>]*>(.*?)</text>', s, re.S)]
    return next((x for x in t if has in x), 'no caption')


# ---------------------------------------------------------------- bench/ARMS.md

OWN = ['supdb', 'supdb-ingest', ours]


def arms():
    with passage("The rosters' table", ARMS, '| `supdb` | both |', whole=True) as p:
        table = {}
        for line in (doc(ARMS).find('| `supdb` | both |') or Block(ARMS, 0, [], False)).lines:
            m = re.match(r'\| `([\w-]+)` \| (in core|bounded|both) \|', line)
            if m:
                table[m.group(1)] = m.group(2)
        core = {a for k in 'ni' for a in R.arms(k, 0)} - {'floor'}
        lim = {a for k in 'ni' for b in (G1, G125) for a in R.arms(k, b)} - {'floor'}
        t_core, t_lim = {a for a, w in table.items() if w != 'bounded'}, {a for a, w in table.items() if w != 'in core'}
        for where, have, told in (('in memory', core, t_core), ('under a limit', lim, t_lim)):
            print(f'  {where}: the table has {len(told)} arms, the rows {len(have)}')
            print(f'      in the rows and not the table: {", ".join(sorted(have - told)) or "none"}')
            print(f'      in the table and not the rows: {", ".join(sorted(told - have)) or "none"}')
            RESULT.append((p.title, p.at, f'the arms {where}', f'{len(told)} arms', f'{len(have)} arms' + (f', {", ".join(sorted(have - told))} beside the table' if have - told else '')
                           + (f', without its {", ".join(sorted(told - have))}' if told - have else ''), 'no cell' if not have else 'HOLDS' if have == told else 'DIFFERS', 'the arms of the rows'))

    with passage("LMDB's append", ARMS, "The row's audit says it fired", figs={'one': r'\(`appended_per_record`, (one)\)'}) as p:
        seen = {}
        for (k, b, z, a, w, q), by in R.d.items():
            if (w, q) == ('bound-start', 'appended_per_record'):
                seen.setdefault(a, []).extend(s for v in by.values() for s in v)
        p.words('one', all(s == 1 for v in seen.values() for s in v) if seen else None,
                '; '.join(f'{a} {num(min(v))} to {num(max(v))} over {len(v)} passes' for a, v in sorted(seen.items())) or 'no count in these rows', 'records an append each')

    with passage("What a load's sync answers ahead of", ARMS, 'Where a load sealed nothing before it', 'past that it waits for them', figs={
            'to': r'Where a load sealed nothing before it, (up to a hundred thousand keys)'}) as p:
        in_flight(p, 'to')
    with passage('What the buffered arm leaves running', ARMS, '`supdb-ingest` does not, and after a shuffled load', figs={
            'from': r'(from three hundred thousand keys on), leaves (a merge in flight)'}) as p:
        merging(p, 'from')

    with passage("RocksDB's kills under a small limit", ARMS, 'Without it `rocksdb-tuned-lz4` is killed within', 'counts for no cell of RocksDB', figs={
            'secs': r'is killed within (\d+) seconds in each of (\w+) runs', 'with': r'and with it ends (three of three) there',
            'heaps': r'\((`malloc_heaps`)\)'}) as p:
        six = long_kills(lambda w, lim: w == 'updates-uniform' and lim)
        older = [x for x in six if x['arm'] == 'rocksdb-tuned-lz4' and x['sha'] in ('15b5e3a', '6bee8d8')]
        gone = [x['after'] for x in older if x['killed']]
        t = p.said('secs')
        p.words('secs', len(gone) == len(older) == 6 and max(gone) <= float(t or 0) if older else None,
                f'killed in {len(gone)} of {len(older)} runs at those two commits, after ' + ', '.join(f'{x:.0f}' for x in gone) + ' s', 'seconds before the kill, and the runs')
        mine = [x for x in six if x['arm'] == 'rocksdb-tuned-lz4' and x['mine']]
        p.words('with', None if not mine or all(x['killed'] for x in mine) and mine[0]['sha'] in ('15b5e3a', '6bee8d8') else not any(x['killed'] for x in mine),
                f"this commit's long row: {sum(x['killed'] for x in mine)} of {len(mine)} killed" if mine else 'this commit has no such long row', 'the runs on one heap')
        print('      every committed long row of uniform updates under a limit:')
        for x in six:
            print(f"        {x['file']} {x['lim'] >> 20} MiB {x['arm']:<24} run {x['run']}: " + (f"killed after {x['after']:.1f} s, past its {x['past']}" if x['killed'] else f"ended, {x['secs']:.0f} s")
                  + (f", heaps {x['heaps']}" if x['heaps'] is not None else ''))
        seen = {}
        for (k, b, z, a, w, q), by in R.d.items():
            if (w, q) == ('bound-start', 'malloc_heaps'):
                seen.setdefault(a, []).extend(s for v in by.values() for s in v)
        rocks = {a: v for a, v in seen.items() if a.startswith('rocksdb')}
        p.words('heaps', all(s == 1 for v in rocks.values() for s in v) if rocks else None,
                '; '.join(f'{a} {num(min(v))} to {num(max(v))}' for a, v in sorted(seen.items())) or 'these rows hold no such count (it is from ebb47759e)', 'heaps a pass under a limit')
        note('Rows under a limit from before ebb47759e had RocksDB on a heap for each thread: they stand for nothing against it.')

    with passage("FASTER's room under a limit", ARMS, 'A sixteenth is room enough', figs={'ends': r'(every pass of a row ends with it)'}) as p:
        dead = kills()
        held = sorted({(KEYNAME[k], under(b), z, a) for (k, b, z, a, w, q) in R.d if b and a.startswith('faster') and w == 'load' and z})
        p.words('ends', not dead if held and sixteenth() else None, f'passes the limit killed in these rows: {len(dead)}' + (': ' + '; '.join(map(str, dead[:6])) if dead else '')
                + ('' if sixteenth() else ', but they are from before ebb47759e and left an eighth of the limit'), 'the passes killed')
        for a in ('faster', 'faster-readcache'):
            print(f'      {a} stands at ' + ('; '.join(f'{z:,} {k} {b}' for k, b, z, x in held if x == a) or 'no size under a limit'))
        left_out()
    with passage("FASTER's room under a limit: an eighth", ARMS, 'With an eighth, two pages of 32 MiB fewer', generic=True) as p:
        stands(p, 'an eighth against a sixteenth')

    with passage("FASTER's read cache: where it has no room", ARMS, 'A bound with no room for both logs beside the copies', figs={'none': r'at ten million keys 1 GiB has (none)'}) as p:
        has = [k for k in 'ni' if R.v('faster-readcache', 'load', 'ops_per_s', M10, k, G1)]
        ran = [k for k in 'ni' if R.v('faster', 'load', 'ops_per_s', M10, k, G1)]
        why = [(x[0], x[1]) for _, r in R.rows for x in (r.get('left_out') or []) if x[0] == 'faster-readcache' and 'log' in x[1]]
        p.words('none', None if not ran else not has, (f'faster stands there over {" and ".join(KEYNAME[k] for k in ran)}, faster-readcache over {" and ".join(KEYNAME[k] for k in has) or "neither"}'
                if ran else 'these rows hold no ten million keys under 1 GiB'), 'its cells at ten million keys under 1 GiB')
        for a, w in sorted(set(why)):
            print(f'      a row says: {a}: {w}')
        print('      the limit as the suite divides it, in pages of 32 MiB, and the records\' own bytes in FASTER\'s log (136 each):')
        for z in BIG:
            for b in (G1, G125):
                print(f'        {z:,} keys {under(b)}, records {z * 136 / (32 << 20):.1f} pages: ' + '; '.join(f'{when} {room(z, b, spare)}' for when, spare in (('now, a sixteenth spare,', 16), ('the rows before ebb47759e, an eighth,', 8))))

    with passage("FASTER's read cache over FASTER at ten million keys", ARMS, 'Over `faster` at ten million keys under 1.25 GiB it runs', 'the loads are level', figs={
            'C': r'runs mix C at (\S+x and \S+x) where', 'B': r'B at (\S+x and \S+x),', 'A': r'A at (\S+x and \S+x) and F', 'F': r'F at (\S+x and \S+x), and D',
            'D': r'D, which reads the newest keys, at (\S+x and \S+x)\.', 'scattered': r'it is (behind in all five, from \S+x in C to \S+x in D)',
            'reads': r'uniform keys read at (\S+x to \S+x) on', 'loads': r'(the loads are level)'}) as p:
        print('  the text stands on its own (a pairing of two rounds over numbered keys, at 6ad03f8a6, which left an eighth of the limit); what the rows hold of the same cells:')
        cell = lambda w, q, k: Cell('faster-readcache', 'faster', w, q, M10, k, G125)  # noqa: E731
        two = lambda w, q: '; '.join(f'{KEYNAME[k]} {cell(w, q, k).show()}' for k in 'ni')  # noqa: E731
        for x in 'CBAFD':
            p.out(p.said(x), f'mix {x}, hot keys adjacent', two(f'mix100-{x}', 'ops_per_s'), 'stands on its own')
        p.out(p.said('scattered'), 'the five mixes, hot keys scattered', ' | '.join(f'{x}: {two(f"mix100s-{x}", "ops_per_s")}' for x in NOSCAN), 'stands on its own')
        p.out(p.said('reads'), 'uniform reads on one to three threads', ' | '.join(f'{q[-2:]}: {two(w, q)}' for w, q in READS), 'stands on its own')
        p.out(p.said('loads'), 'the loads, ordered and shuffled', ' | '.join(two(w, q) for w, q in LOADS), 'stands on its own')
        grid('faster-readcache', 'faster', LOADS + READS + ABSENT + ADJ + SCR, BIG, (G1, G125), verdict=True)

    with passage("What a killed process cost FASTER's neighbour", ARMS, 'runs the scan workloads, E and the recovery workloads as well', 'closes the run', figs={
            'shuffled': r'of a shuffled load, (every batch no seal\'s manifest covered, which at a rung that seals nothing is all of them)',
            'ordered': r'of an ordered load of numbered keys (the last two mebibytes and what the thread that writes them is behind by)',
            'ids': r'of one over random ids (none)'}) as p:
        lost = lambda w, k: {z: R.v(ours(R, k), w, 'unrecovered_batches', z, k) for z in LADDER}  # noqa: E731
        sh = {k: lost('recover-shuffled', k) for k in 'ni'}
        have = [(z, v) for k in 'ni' for z, v in sh[k].items() if v]
        p.words('shuffled', all(min(v) == z / 1000 for z, v in have if z <= 100_000) if have else None,
                '; '.join(f'{KEYNAME[k]} ' + ', '.join(f'{num(st.median(v))} of {z // 1000:,} at {z:,}' for z, v in sh[k].items() if v) for k in 'ni'), 'batches lost of a shuffled load')
        o = {z: v for z, v in lost('recover', 'n').items() if v}
        p.words('ordered', all(min(v) <= 2**21 / (1000 * REC) + 1 for v in o.values()) if o else None,
                ', '.join(f'{num(st.median(v))} ({num(min(v))}-{num(max(v))}) at {z:,}' for z, v in o.items()) + f'; two mebibytes are at most {2**21 / (1000 * REC):.0f} batches', 'batches lost of an ordered load')
        i = {z: v for z, v in lost('recover', 'i').items() if v}
        p.words('ids', all(max(v) == 0 for v in i.values()) if i else None, ', '.join(f'{num(max(v))} at {z:,}' for z, v in i.items()), 'of an ordered load over random ids')
        amounts([ours], [('recover', 'unrecovered_batches'), ('recover-shuffled', 'unrecovered_batches')], LADDER)

    with passage("RocksDB's small buffers", ARMS, 'In the arms of small buffers a load in memory fills', 'and fewer as a buffer rises', figs={
            'up': r'fills (about thirty-two) of them from three hundred thousand keys up', 'small': r'and (2\.5, 7\.5 and 25) at ten, thirty',
            'stall': r'(every stall RocksDB takes there is its memtable limit)'}) as p:
        fills = {}
        for a in ('rocksdb-tuned-smallbuffers', 'rocksdb-tuned-nosync-smallbuffers'):
            for k in 'ni':
                for z in LADDER:
                    v = R.v(a, 'bound-start', 'write_buffer_bytes', z, k)
                    if v:
                        fills.setdefault(z, set()).add(round(z * REC / st.median(v), 1))
        txt = ', '.join(f'{"/".join(map(str, sorted(v)))} at {z:,}' for z, v in fills.items())
        p.words('up', all(31 <= x <= 33 for z, v in fills.items() if z >= 300_000 for x in v) if fills else None, txt or 'no count', 'a store\'s records over its write buffer')
        p.words('small', [fills.get(z) for z in LADDER[:3]] == [{2.5}, {7.5}, {25.0}] if fills else None, txt or 'no count', 'the same at the small sizes')
        why, loads = {}, {0: 0, 1: 0}
        for (k, b, z, a, w, q), by in R.d.items():
            m = re.match(r'(load|shuffled)_stalls_(l0|memtable|pending_bytes)_(?:stops|delays)$', q)
            if w == 'bound-start' and m and a.startswith('rocksdb'):
                v = [s for x in by.values() for s in x if s is not None]
                loads[bool(b)] += len(v) if q.endswith('memtable_stops') else 0
                why.setdefault((bool(b), m.group(2)), [0, set()])
                why[(bool(b), m.group(2))][0] += sum(v)
                if any(v):
                    why[(bool(b), m.group(2))][1].add(f'{a} at {z:,} {KEYNAME[k]}')
        said = lambda b: ', '.join(f'{c.replace("_", " ")} {num(n)}' + (f' ({"; ".join(sorted(at))})' if at else '') for (x, c), (n, at) in sorted(why.items()) if x == b)  # noqa: E731
        small_ = [n for (b, c), (n, at) in why.items() if c != 'memtable']
        p.words('stall', not any(small_) if why else None, f'stops and delays by cause over every arm of RocksDB, in memory, {loads[0]} loads: {said(False) or "no count"}; under a limit, {loads[1]} loads: {said(True) or "no count"}'
                + ('; so the rows have no stall of another cause, and in memory none at all' if why and not any(n for (b, c), (n, at) in why.items() if not b) else ''), 'the causes RocksDB counts')

    with passage('When the live table seals', ARMS, "supdb's live table seals at 32 MiB", figs={'to': r'(up to a hundred thousand keys) its shuffled load never seals before the `sync`'}) as p:
        recs = {z: z * REC / 2**20 for z in LADDER}
        p.words('to', recs[100_000] < 32 <= recs[300_000], ', '.join(f'{x:.1f} MiB at {z:,}' for z, x in recs.items()) + ' of keys and values against a table of 32 MiB', 'the records a load brings')
        got = {(k, z): [R.v('supdb', 'recover-shuffled', q, z, k) for q in ('replayed_table_bytes', 'seal_threshold_bytes')] for k in 'ni' for z in LADDER}
        got = {at: (st.median(x) / (at[1] * REC), st.median(t)) for at, (x, t) in got.items() if x and t}
        small, large = [x for (k, z), (x, t) in got.items() if z <= 100_000], [x for (k, z), (x, t) in got.items() if z >= M1]
        p.words('to', all(x > 0.99 for x in small) and all(x < 0.99 for x in large) if small and large else None,
                '; '.join(f'{KEYNAME[k]} ' + ', '.join(f'{num(got[(k, z)][0])} at {z:,} (sealed at {got[(k, z)][1] / 2**20:.0f} MiB)' for z in LADDER if (k, z) in got) for k in 'ni') or 'no count',
                'what of its records a shuffled load killed before its sync had in no sealed file, so the next open replays them (recover-shuffled:replayed_table_bytes)')

    with passage("What supdb's sync answers ahead of", ARMS, "Where that seal is the store's first", figs={'to': r"is the store's first, (up to a hundred thousand keys), it answers once"}) as p:
        in_flight(p, 'to', False)
    with passage('What the reads after a load are of', ARMS, 'So the reads at every rung are of', figs={
            'zero': r'\(`memtable_entries` in the audit, (zero for both after every load)\)', 'to': r'whose reads (up to three hundred thousand keys) are of the memtable'}) as p:
        mem = lambda a, k, z: R.v(a, 'bound-start', 'memtable_entries', z, k)  # noqa: E731
        names = [a for a in R.arms('n', 0) if R.v(a, 'bound-start', 'memtable_entries', M1, 'n') or R.v(a, 'bound-start', 'memtable_entries', M3, 'n')]
        keep = [a for a in names if a.endswith('-memtable')]
        rest = {a: [s for k in 'ni' for z in LADDER for s in (mem(a, k, z) or [])] for a in names if a not in keep}
        p.words('zero', all(s == 0 for v in rest.values() for s in v) if rest else None, '; '.join(f'{a} {num(max(v))}' for a, v in rest.items() if v) + ' at the most, of every size', 'entries left in a memtable')
        got = {z: [s for a in keep for k in 'ni' for s in (mem(a, k, z) or [])] for z in LADDER}
        p.words('to', all(min(v) == z for z, v in got.items() if v and z <= 300_000) and all(max(v) < z for z, v in got.items() if v and z > 300_000) if any(got.values()) else None,
                '; '.join(f'{num(min(v))} of {z:,}' for z, v in got.items() if v), ' and '.join(keep) + ' keep')
    with passage('The arms that keep their memtable', ARMS, 'Over them the arms that keep the memtable are faster', 'mix D, which is faster', figs={
            'to': r'faster at (ten thousand to three hundred thousand keys)', 'at': r'(at a million level but for the durable scan on one thread, which is slower, and mix D, which is faster)'}) as p:
        print('  the text stands on its own (the pairings it links, bench/EVIDENCE.md, RocksDB\'s settings, paired, at 75fc5592c); the rows run the same two arms:')
        one = lambda w, q: '; '.join(f'{z // M1}M {KEYNAME[k]} {Cell("rocksdb-tuned-memtable", "rocksdb-tuned", w, q, z, k).show()}' for z in (M1, M3) for k in 'ni')  # noqa: E731
        p.out(p.said('at'), 'at a million, and the rows\' three million: the durable scan on one thread', one('scan', 'entries_per_s'), 'stands on its own')
        p.out(p.said('at'), 'the same: mix D, its hot keys scattered', one('mix100s-D', 'ops_per_s'), 'stands on its own')
        p.out(p.said('at'), 'the same: mix D, its hot keys adjacent', one('mix100-D', 'ops_per_s'), 'stands on its own')
        p.out(p.said('to'), 'faster up to there', 'the grid under this', 'stands on its own')
        for a, c in (('rocksdb-tuned-memtable', 'rocksdb-tuned'), ('rocksdb-tuned-nosync-memtable', 'rocksdb-tuned-nosync')):
            grid(a, c, LOADS + READS + SCANS + [(f'mix100-{x}', 'ops_per_s') for x in MIXES] + [(f'mix100s-{x}', 'ops_per_s') for x in MIXES], LADDER, (0,), 'ni')

    with passage("The first version's compiler", ARMS, 'the compiler the earliest banked row records', figs={'rustc': r'the earliest banked row records \(rustc ([\d.]+\d)'}) as p:
        h = heads()[0]
        p.words('rustc', (h['rustc'] or '').split()[1:2] == [p.said('rustc')], f'{h["path"]}: {h["rustc"]}', 'the earliest row')


def sixteenth():
    """Whether these rows were taken with a sixteenth of the limit left beside FASTER, and RocksDB on one heap (ebb47759e)."""
    return any(q == 'malloc_heaps' for (k, b, z, a, w, q) in R.d)


def room(keys, bound, spare):
    """The pages FASTER's log has under a limit, and its log's and its read cache's in the arm with one (bench/src/engines.rs, `faster_sizes` and
    `faster_cache_sizes`, from 6ad03f8a6 on)."""
    page, over, least = 32 << 20, 128 << 20, 6
    half = max(keys // 2, 1024)
    table = (half if half & (half - 1) == 0 else 1 << (half.bit_length() - 1)) * 64
    log = (bound - table - over - bound // spare) // page
    if log < least:
        return 'no log'
    free = max(log * page - table - over // 2, 0) // page
    cache = max(free // 3, least)
    return f'a log of {log}, and with the cache ' + (f'{free - cache} of log and {cache} of cache' if free - cache >= least else f'none ({free} are left for both)')


def left_out():
    for p, r in R.rows:
        if not r['machine'].get('mem_limit_bytes'):
            continue
        for a, why in r.get('left_out') or []:
            if a.startswith('faster') and 'binding' not in why:
                print(f'      {p[len(BENCH):]} leaves out {a}: {why}')


def long_kills(want):
    out = []
    for path in sorted(glob.glob(BENCH + 'runs/long/*.json')):
        r = json.load(open(path))
        lim = r['machine'].get('mem_limit_bytes')
        for x in r.get('runs') or []:
            if want(x['workload'], lim):
                out.append({'file': path[len(BENCH) + 5:], 'sha': r['sha'][:7], 'lim': lim, 'arm': x['arm'], 'run': x['run'], 'killed': bool(x.get('killed')),
                            'after': x.get('killed_after'), 'past': x.get('killed_past'), 'secs': (x.get('line') or {}).get('secs') or 0,
                            'heaps': x.get('malloc_heaps', (x.get('end') or {}).get('malloc_heaps')), 'mine': any(path == p for p, _ in R.long), 'workload': x['workload']})
    return out


SETTLED_FIRST = '20261223T144225Z'  # eee5b8bca: from it until ebb47759e a store was settled before the shuffled load's counts were read
NOT_TOLD = 'The rows from eee5b8bca until ebb47759e read the shuffled load\'s counts after the store had been settled, and have 0 whatever stood; those before and after read them where its clock stopped.'


def where_it_stopped(arm, q):
    """A count of what ran on where the clock of a shuffled load stopped, {(keys, size): samples}, and the rows it is of: this run's where they can say, else
    the newest committed rows in memory that can, a file to a shape."""
    if any(R.v(arm, 'bound-start', 'shuffled_settle_us', z, k) for k in 'ni' for z in LADDER):
        return {(k, z): v for k in 'ni' for z in LADDER for v in [R.v(arm, 'bound-start', q, z, k)] if v}, 'these rows'
    got, files = {}, []
    for h in reversed(heads()):
        if h['scale'] != 'full' or h['utc'] >= SETTLED_FIRST or arm not in h['arms']:
            continue
        k = 'i' if h['ids'] else 'n'
        if any((k, z) not in got for z in h['sizes']):
            new = {at: v for at, v in (((k, z), only(h['path']).v(arm, 'bound-start', q, z, k)) for z in h['sizes']) if v and at not in got}
            got.update(new)
            files += [h['path']] if new else []
        if all(('n', z) in got for z in LADDER):
            break
    return got, 'the newest committed rows that can say it, ' + ', '.join(files) if files else 'no committed row'


def rounds_of(have):
    return '; '.join(f'{KEYNAME[k]} ' + ', '.join(f'{sum(1 for s in have[(k, z)] if s)} of {len(have[(k, z)])} rounds at {z:,}' for z in LADDER if (k, z) in have) for k in 'ni' if any(x == k for x, _ in have))


def in_flight(p, name, table=True):
    """supdb's first seal still to be synced where an ordered or a shuffled load's clock stopped: in every round to a hundred thousand keys, in none above."""
    have = {(k, z): v for k in 'ni' for z in LADDER for v in [R.v('supdb', 'bound-start', 'load_seal_in_flight', z, k)] if v}
    told, rows = where_it_stopped('supdb', 'shuffled_seal_in_flight')

    def split(x):
        small, large = [v for (k, z), v in x.items() if z <= 100_000], [v for (k, z), v in x.items() if z > 100_000]
        return (any(s for v in small for s in v) and not any(s for v in large for s in v)) if small and large else None

    p.words(name, split(have), 'an ordered load ends with its seal in flight in ' + (rounds_of(have) or 'no row'), 'the sizes, of an ordered load')
    p.words(name, split(told), f'a shuffled load, in {rows}: ' + (rounds_of(told) or 'nothing'), 'the sizes, of a shuffled load')
    if table:
        counts(OWN, 'bound-start', 'load_seal_in_flight', LADDER)
        counts(OWN, 'bound-start', 'shuffled_seal_in_flight', LADDER)
        note(NOT_TOLD)


def merging(p, name):
    have, rows = where_it_stopped('supdb-ingest', 'shuffled_merge_in_flight')
    small, large = [x for (k, z), x in have.items() if z < 300_000], [x for (k, z), x in have.items() if z >= 300_000]
    p.words(name, (not any(s for x in small for s in x) and all(any(x) for x in large)) if small and large else None,
            f'{rows}: ' + (rounds_of(have) or 'nothing'), 'a merge in flight where the clock stopped')
    counts(['supdb', 'supdb-ingest', ours], 'bound-start', 'shuffled_merge_in_flight', LADDER)
    counts(['supdb', 'supdb-ingest', ours], 'bound-start', 'shuffled_settle_us', LADDER)
    note(NOT_TOLD)


# ---------------------------------------------------------------- bench/README.md and bench/DESIGN.md


def full_top():
    full = [h for h in heads() if h['scale'] == 'full' and h['sizes']]
    top = max((h['sizes'][-1] for h in full), default=None)
    mine = [(p[len(BENCH) + 5:], sorted({m['size'] for m in r['measurements'] if m.get('size')})) for p, r in R.rows if not r['machine'].get('mem_limit_bytes')]
    return top, f'the largest store of the {len(full)} committed full rows has {top:,} keys; this run\'s: ' + ('; '.join(f'{p} {z[0]:,} to {z[-1]:,}' for p, z in mine if z) or 'none')


def reps_of(r):
    """The rounds a row was asked for, or those its cells hold where an older row does not say."""
    return (r.get('asked') or {}).get('reps') or max((len(m['samples']) for m in r['measurements'] if m.get('size')), default=0)


def suite():
    with passage("The suite's README: the committed full rows", BREADME, 'The committed full rows stop at', figs={'top': r'The committed full rows stop at (three million keys)'}) as p:
        top, say = full_top()
        p.words('top', top == M3, say, 'their largest store')

    with passage('DESIGN: what a load answers ahead of', BDESIGN, 'Where a durable or buffered load of supdb', figs={'to': r'as at (a hundred thousand keys and fewer), the'}) as p:
        in_flight(p, 'to', False)
        print('      the counts are under the same sentence of bench/ARMS.md, above')
    with passage('DESIGN: what the buffered arm leaves running', BDESIGN, '`supdb-ingest`, which leaves that to the background', figs={
            'from': r'(from three hundred thousand keys on, with a merge running)'}) as p:
        merging(p, 'from')

    with passage('DESIGN: RocksDB beside the offered rates', BDESIGN, 'At these rates `rocksdb-tuned` fills no write buffer', 'says how often', figs={
            'none': r'`rocksdb-tuned` (fills no write buffer)', 'one': r'the arm that keeps its memtable (fills one at most)',
            'often': r'(the more often the higher the rate and the smaller the store)'}) as p:
        rates = ['beside-10k', 'beside-30k', 'beside-100k']
        most = lambda a: [s for w in rates for z in LADDER for k in 'ni' for s in (R.v(a, w, 'rewrites', z, k) or [])]  # noqa: E731
        a, m = most('rocksdb-tuned') + most('rocksdb-tuned-nosync'), most('rocksdb-tuned-memtable') + most('rocksdb-tuned-nosync-memtable')
        p.words('none', max(a) == 0 if a else None, f'at most {num(max(a)) if a else "-"} flushes in {len(a)} passes', 'rocksdb-tuned and its buffered twin')
        p.words('one', max(m) <= 1 if m else None, f'at most {num(max(m)) if m else "-"} in {len(m)} passes', 'the two arms that keep a memtable')
        mid = lambda a, w, z, k: (lambda v: st.median(v) if v else None)(R.v(a, w, 'rewrites', z, k))  # noqa: E731
        ok = []
        for x in ('supdb', 'rocksdb-tuned-smallbuffers'):
            for k in 'ni':
                by_rate = [[mid(x, w, z, k) for w in rates] for z in LADDER]
                by_size = [[mid(x, w, z, k) for z in LADDER] for w in rates]
                if all(v is not None for row in by_rate for v in row):
                    ok.append(all(row == sorted(row) for row in by_rate) and all(row[0] >= row[-1] for row in by_size))
        p.words('often', all(ok) if ok else None, 'medians never fall as the rate rises, and the largest store has no more than the smallest' if ok and all(ok) else 'see the counts', "supdb's seals and merges, the small buffers' flushes")
        amounts(['supdb', 'supdb-ingest', ours, 'rocksdb-tuned', 'rocksdb-tuned-memtable', 'rocksdb-tuned-smallbuffers'], [(w, 'rewrites') for w in rates], LADDER, (0,), 'n')
        short = {}
        for p_, r in R.rows:
            for x, why in r.get('left_out') or []:
                m = re.match(r'(beside-\w+) .* at (\d+), rep \d+: it took (\d+) updates', why)
                if m:
                    short.setdefault((p_[len(BENCH) + 5:], x, int(m.group(2)), m.group(1)), []).append(int(m.group(3)))
        print('      arms that did not take an offered rate, whose reads and tails are no cell there:' + ('' if short else ' none'))
        for (f, x, z, w), took in sorted(short.items()):
            print(f'        {f}: {x}, {w} at {z:,}: in {len(took)} rounds, {min(took):,} to {max(took):,} updates a second')
    with passage("DESIGN: a tail's samples", BDESIGN, 'of the offered rates only `beside-100k` makes', figs={'n': r'only (`beside-100k` makes a hundred commits, and none a thousand)'}) as p:
        n = {w: [s for (k, b, z, a, w2, q), by in R.d.items() if (w2, q) == (w, 'commits') for v in by.values() for s in v] for w in ('beside-10k', 'beside-30k', 'beside-100k')}
        ok = all(n.values())
        p.words('n', max(n['beside-10k'] + n['beside-30k']) < 100 <= min(n['beside-100k']) and max(n['beside-100k']) < 1000 if ok else None,
                '; '.join(f'{w} {num(min(v))} to {num(max(v))} commits a round, over {len(v)} passes' for w, v in n.items() if v), 'the commits of a round, in memory and under a limit')

    with passage("DESIGN: a bounded row's divisor", BDESIGN, 'The divisor is ten times', figs={'ten': r'(never less than ten)'}) as p:
        div = {}
        for (k, b, z, a, w, q), by in R.d.items():
            if (w, q) == ('bound-start', 'ops_div'):
                div.setdefault((z, b), set()).update(s for v in by.values() for s in v)
        p.words('ten', min(s for v in div.values() for s in v) >= 10 if div else None,
                '; '.join(f'{"/".join(num(s) for s in sorted(v))} at {z:,} {under(b)}' for (z, b), v in sorted(div.items())) or 'no count', 'the divisor')

    long_passes()

    with passage('DESIGN: the reps', BDESIGN, 'All arms run together, a rep at a time', 'a process of its own', figs={
            'mem': r'(five or seven reps) in one process in memory', 'lim': r'and (three) under a bound'}) as p:
        reps = {}
        for path, r in R.rows + R.held + R.first:
            kind = 'under a limit' if r['machine'].get('mem_limit_bytes') else 'in memory'
            reps.setdefault(kind, []).append((path[len(BENCH) + 5:], reps_of(r), len(r.get('resumptions') or []) + 1))
        p.words('mem', {x[1] for x in reps.get('in memory', [])} <= {5, 7} if reps.get('in memory') else None, '; '.join(f'{f}: {n} reps, {s} sittings' for f, n, s in reps.get('in memory', [])), 'in memory')
        p.words('lim', {x[1] for x in reps.get('under a limit', [])} == {3} if reps.get('under a limit') else None, '; '.join(f'{f}: {n} reps, {s} sittings' for f, n, s in reps.get('under a limit', [])), 'under a limit')

    with passage('DESIGN: the scales', BDESIGN, '| `quick` | 300 000 keys |', whole=True, figs={
            'quick': r'\| `quick` \| (300 000 keys \| 5) \|', 'full': r'times the machine\'s memory \| (7) \|', 'ooc': r'\| `ooc` \| (ten million keys)[^|]*\| (\d+) \|'}) as p:
        print("  the suite's settings, and what these rows were asked for:")
        for path, r in R.rows + R.held + R.first:
            z = sorted({m['size'] for m in r['measurements'] if m.get('size')})
            print(f"      {path[len(BENCH) + 5:]}: {z[0]:,} to {z[-1]:,} keys, {reps_of(r)} reps, {under(r['machine'].get('mem_limit_bytes') or 0)}, {r.get('keys') or 'Numbered'}")
        lim = [r for _, r in R.rows if r['machine'].get('mem_limit_bytes')]
        top = max((m['size'] for r in lim for m in r['measurements'] if m.get('size')), default=0)
        every_ = sorted({z for h in heads() if h['scale'] == 'ooc' for z in h['sizes']})
        p.words('ooc', top == M10 if top >= M10 else None, f'the largest store of these rows under a limit has {top:,} keys' + (f', of every committed row {every_[-1]:,}' if every_ else ''), 'the top of ooc')
    with passage('DESIGN: the committed full rows', BDESIGN, 'The committed full rows were stopped at', figs={'top': r'The committed full rows were stopped at (three million keys)'}) as p:
        top, say = full_top()
        p.words('top', top == M3, say, 'their largest store')

    with passage('DESIGN: the bounded roster', BDESIGN, 'The roster is the default', 'clearly out of core under the second', figs={
            'runs': r'It runs under (1\.25 GiB and under 1 GiB, each at three and ten million keys)', 'edge': r"LMDB's file is (at the edge of fitting) under the first",
            'half': r'where (a few megabytes move its rates by half)', 'out': r'and (clearly out of core) under the second'}) as p:
        told = {'supdb', 'supdb-nocache', 'supdb-cache256tofit', 'supdb-noadvice', 'supdb-nozpages', 'lmdb-nordahead', 'rocksdb-tuned', 'rocksdb-tuned-smallbuffers',
                'rocksdb-tuned-lz4', 'rocksdb-tuned-lz4-block4k', 'faster', 'faster-readcache', 'supdb-heldpartinplace'}
        have = {a for k in 'ni' for b in (G1, G125) for a in R.arms(k, b)} - {'floor'}
        print(f'  the roster it lists, 13 arms: in the rows and not in it {", ".join(sorted(have - told)) or "none"}; in it and not in the rows {", ".join(sorted(told - have)) or "none"}')
        grid_ = {(b, k): [z for z in R.sizes('supdb', k, b) if z >= M3] for b in (G1, G125) for k in 'ni'}
        kinds = [k for k in 'ni' if any(grid_[(b, k)] for b in (G1, G125))]
        full = {(b, k): sorted({z for h in heads() if h['scale'] == 'ooc' and h['bound'] == b and h['ids'] == (k == 'i') and 'supdb' in h['arms'] for z in h['sizes'] if z >= M3}) for b in (G1, G125) for k in 'ni'}
        told_ = lambda g: '; '.join(f'{under(b)}, {KEYNAME[k]}: {", ".join(f"{z:,}" for z in v) or "none"}' for (b, k), v in g.items())  # noqa: E731
        p.words('runs', all(grid_[(b, k)] == BIG for k in kinds for b in (G1, G125)) or (None if set(z for v in grid_.values() for z in v) <= set(BIG) else False) if have else None,
                f'these rows: {told_(grid_)}; every committed row under a limit: {told_(full)}', 'the stores these rows hold')
        over = {}
        for b in (G1, G125):
            for k in 'ni':
                x = Amount('lmdb-nordahead', *DISK, M10, k, b)
                if x.ok:
                    over[(b, k)] = x.mm * M10 * REC / b
        say = '; '.join(f'{v:.2f} {under(b)}, {KEYNAME[k]}' for (b, k), v in over.items())
        e, o = [v for (b, k), v in over.items() if b == G125], [v for (b, k), v in over.items() if b == G1]
        p.words('edge', all(0.9 <= v <= 1.05 for v in e) if e else None, say or 'no ten million keys in these rows', "LMDB's file over the limit at ten million keys")
        p.words('out', all(v > 1.1 for v in o) if o else None, say or 'no ten million keys in these rows', 'the same under 1 GiB')
        hist = lmdb_edge()
        p.words('half', None, 'no row moves the limit by megabytes. Over the commits its file stood at two sizes, and its one-thread reads under 1.25 GiB at each: '
                + '; '.join(f'{r:.2f} of the limit, {min(v):,.0f} to {max(v):,.0f} a second over {len(v)} rows' for r, v in sorted(hist.items())), "LMDB's rate at the edge")
        amounts(['lmdb-nordahead'], [DISK] + READS, BIG, (G1, G125))

    with passage("DESIGN: the figure of a store's ratio to its bound", BDESIGN, 'The store is at', figs={
            'ratio': r'The store is at (\d\.\d+ to \d\.\d+) times its bound here', 'none': r'(no row of values that do not compress is banked)'}) as p:
        cap = caption('docs/figures/ooc/latest/ooc-read-reads_per_s-by-ratio.svg', ' · bounds ')
        sha = (re.search(r'· ([0-9a-f]{7}) ·', cap) or [None, None])[1]
        drawn = {round(z * REC / h['bound'], 3) for h in heads() if sha and h['scale'] == 'ooc' and sha in h['path'] and h['bound'] for z in h['sizes'] if z >= M3}
        mine = {round(s, 3) for (k, b, z, a, w, q), by in R.d.items() if (w, q) == ('bound-start', 'store_to_bound') for v in by.values() for s in v}
        t = p.said('ratio')
        p.words('ratio', [f'{min(drawn):.2f}', f'{max(drawn):.2f}'] == t.split(' to ') if drawn and t else None,
                f'the committed figure is of {sha}, whose stores are at {", ".join(f"{x:.2f}" for x in sorted(drawn)) or "-"}; the rows of this run at {", ".join(f"{x:.2f}" for x in sorted(mine)) or "-"}', "the figure's marks")
        print(f'      its caption: {cap}')
        odd = [h['path'] for h in heads() if h['compress'] != 0.5]
        p.words('none', not odd, f'committed rows of another compressibility: {", ".join(odd) or "none"}, of {len(heads())}', 'the rows')

    with passage('DESIGN: the cold point read, an acceptable loss', BDESIGN, '**The cold point read at ten thousand keys.**', 'an open cell', figs={
            'at': r'The cold point read (at ten thousand keys)\.', 'more': r'(At more keys than that) it is'}) as p:
        cs = {(z, k): Cell(ours(R, k), 'faster', 'read-cold', 'reads_per_s', z, k) for z in LADDER for k in 'ni'}
        say = '; '.join(f'{z:,}: ' + ' / '.join(cs[(z, k)].show() + ' ' + (cs[(z, k)].standing() or '') for k in 'ni') for z in LADDER)
        small = [c for (z, k), c in cs.items() if z == 10_000 and c.ok]
        p.words('at', all(c.mm < 1 for c in small) if small else None, say, 'behind FASTER')
        p.words('more', all(c.mm < 1 for (z, k), c in cs.items() if z > 10_000 and c.ok) if small else None, 'the same cells', 'behind at every size above')


def lmdb_edge():
    """LMDB's one-thread reads at ten million keys under 1.25 GiB, by its file's size over the limit, over every committed row."""
    out = {}
    for h in heads():
        if h['scale'] != 'ooc' or h['bound'] != G125 or M10 not in h['sizes']:
            continue
        r = json.load(open(BENCH + h['path']))
        at = {(m['workload'], m['quantity']): m['samples'] for m in r['measurements'] if m['arm'] == 'lmdb-nordahead' and m.get('size') == M10}
        disk, rate = at.get(DISK), at.get(('read', 'reads_per_s_1t')) or at.get(('read', 'reads_per_s'))
        if disk and rate:
            out.setdefault(round(st.median(disk) * M10 * REC / G125, 2), []).append(st.median(rate))
    return out


def long_passes():
    with passage('DESIGN: the arms of the long passes', BDESIGN, 'In memory the arms are `supdb`', 'why', figs={
            'mem': r'In memory the arms are (.*?) \(`long::ARMS`\)', 'quarter': r"The limited sitting is at (a quarter of the store's records)",
            'lim': r'its arms are those the bounded roster draws: (.*?) \(`long::LIMITED_ARMS`\)', 'none': r'FASTER is in (none at ten million keys)'}) as p:
        seen, quarter, why = {0: [], 1: []}, set(), set()
        for path, r in R.long:
            lim = r['machine'].get('mem_limit_bytes')
            for x in r['runs']:
                if x['workload'] != 'moves' and x['arm'] not in seen[1 if lim else 0]:
                    seen[1 if lim else 0].append(x['arm'])
            if lim:
                quarter.add(round(lim / (r['size'] * REC), 3))
                why |= {(a, t) for a, w, t in r.get('left_out') or [] if a == 'faster' and 'room' not in t and 'log' in t}
        names = lambda s: set(re.findall(r'`([\w-]+)`', s or ''))  # noqa: E731
        p.words('mem', set(seen[0]) == names(p.said('mem')) if seen[0] else None, ', '.join(seen[0]) or 'no long row of this commit in memory', 'in memory')
        p.words('quarter', all(0.24 <= x <= 0.26 for x in quarter) if quarter else None, f'the limit over the records: {", ".join(map(str, sorted(quarter))) or "no such row"}', 'the limit')
        p.words('lim', set(seen[1]) <= names(p.said('lim')) if seen[1] else None, ', '.join(seen[1]) or 'no long row of this commit under a limit', 'under a limit, of those it names')
        p.words('none', bool(why) and 'faster' not in seen[1] if seen[1] else None, '; '.join(t for a, t in sorted(why)) or 'no row says', 'FASTER under that limit')
        for path, r in R.long:
            lim = r['machine'].get('mem_limit_bytes')
            dead = [f"{x['arm']} run {x['run']} after {x['killed_after']:.0f} s" for x in r['runs'] if x.get('killed')]
            print(f"      {path[len(BENCH) + 5:]}: {', '.join(sorted({x['workload'] for x in r['runs']}))}, {r['size']:,} keys, {f'{lim >> 20} MiB' if lim else 'in memory'}, {len(r['runs'])} runs"
                  + (f'; killed: {", ".join(dead)}' if dead else ''))
        if R.long:
            note('docs/measurements.md is to have a section "Ten minutes of a workload", which is in no document today. Its table, from the repository\'s root:')
            print('      python3 handover/rows2/longtab.py ' + ' '.join(path[len(ROOT):] if path.startswith(ROOT) else path for path, _ in R.long))
    with passage('DESIGN: moves, the run that began larger', BDESIGN, 'The first limited run began on a fifth of the keys', figs={'slow': r'the default read (3\.5 times slower)'}) as p:
        say = []
        for path in sorted(glob.glob(BENCH + 'runs/long/*.json')):
            r = json.load(open(path))
            if r['runs'] and r['runs'][0]['workload'] == 'moves' and r['machine'].get('mem_limit_bytes'):
                rate = phases(r)
                say.append(f"{path[len(BENCH) + 5:]} starts at {r['runs'][0]['line']['phases'][0]['files'] / 1e6:.0f} MB on the disk, the stride form over the default: " + ', '.join(
                    f"{n} {num(st.median(rate[('supdb-zstrideforced', n)]) / st.median(rate[('supdb', n)]))}" for n in ('small-reads', 'small-again') if rate.get(('supdb', n)) and rate.get(('supdb-zstrideforced', n))))
        p.words('slow', None, 'no committed row is of that run: each begins on a twelfth of the keys. ' + '; '.join(say), 'the first run, which was not banked')
    with passage("DESIGN: moves, a second form's bytes", BDESIGN, 'a layout that keeps a second form beside the raw one takes', figs={'twice': r'takes (about twice) its records'}) as p:
        got = {}
        for path, r in R.long:
            for x in r['runs']:
                ph = (x.get('line') or {}).get('phases')
                if x['workload'] == 'moves' and ph:
                    got.setdefault(x['arm'], []).append(ph[0]['files'] / (r['size'] // 12 * REC))
        second = {a: v for a, v in got.items() if a not in ('supdb', 'supdb-nozpages')}
        p.words('twice', all(1.8 <= st.median(v) <= 2.4 for v in second.values()) if second else None,
                ', '.join(f'{a} {st.median(v):.2f}' for a, v in got.items()) or 'this commit has no long row of moves', "the first store's files over its records")


def phases(r):
    """(arm, phase) to its rates, a run each: the operations between two phases' beginnings over the time between them."""
    out = {}
    for x in r['runs']:
        line = x.get('line') or {}
        ph = line.get('phases') or []
        for i, a in enumerate(ph):
            ops = lambda c: sum(v for k, v in c.items() if k != 'commits')  # noqa: E731
            end, to = (ph[i + 1]['before'], ph[i + 1]['at']) if i + 1 < len(ph) else (line['asked'], line['secs'])
            if to > a['at']:
                out.setdefault((x['arm'], a['name']), []).append((ops(end) - ops(a['before'])) / (to - a['at']))
    return out


# ---------------------------------------------------------------- what is left


def inventory():
    """Every other block of the documents that holds a figure, so that none is left unread: with the commits it names, or none."""
    print('\n## Every other paragraph with a figure, and the commit it names')
    print('    these stand on their own (a pairing, a count, a probe), or are constants, a model\'s or a program\'s; nothing is computed for them')
    fig = re.compile(r'\d(?:\.\d+)?x\b|\d%|\b\d+\.\d+\b|\b\d[\d,]* (?:ns|us|ms|µs|MB|GB|MiB|GiB|instructions)\b')
    for path in (README, DESIGN, BREADME, BDESIGN, ARMS, MEAS):
        n = 0
        for b in doc(path).blocks:
            if b.printed or b.text.startswith(('<!--', '#')):
                continue
            cut, given = starts(b.text) + [len(b.text)], COVERED.get((path, b.start), [])
            left = [(x, b.text[x:y].strip()) for x, y in zip(cut, cut[1:]) if not any(lo <= x < hi for lo, hi in given)]
            left = [(x, t) for x, t in left if fig.search(re.sub(r'\]\([^)]*\)', '', t))]
            if not left:
                continue
            if path == MEAS and not given and not re.search(r"bench/runs/|\b(?:committed|banked|newest) rows?\b", b.text):
                n += 1
                continue
            commits = [c[:9] for c in re.findall(r'`([0-9a-f]{7,40})`', b.text) if re.search(r'\d', c)]
            print(f'      {path}:{b.line(left[0][0])}  [{", ".join(commits) or "no commit"}]{"  the rest of a passage above:" if given else ""}  {left[0][1][:110]}')
        if path == MEAS:
            print(f'      {path}: {n} more, none of which speaks of a committed row: each section ends with its own command and commit')


def main():
    global R
    args = sys.argv[1:]
    if not args or args[0] in ('-h', '--help'):
        print(__doc__)
        return 2
    R = Rows(args[0], args[1] if len(args) > 1 else None)
    print(f'# The figures outside ROADMAP.md, from the rows of {args[0]}' + (f' and, under a limit, of {args[1]}' if len(args) > 1 else ''))
    print('# a cell reads: median over median (lowest round-highest round) ~geometric mean of the rounds; above 1 the first arm is the better')
    if not R.rows:
        loud(f'no row of {args[0]}{" or " + args[1] if len(args) > 1 else ""} under {R.runs}')
    for p, r in R.rows + R.long + R.first + R.held:
        m = r.get('measurements') or []
        sizes = sorted({x.get('size') for x in m if x.get('size')}) or [r.get('size')]
        arms_ = {x['arm'] for x in m} or {x['arm'] for x in r.get('runs') or []}
        fs = r['machine'].get('filesystem') or ''
        print(f'#   {p[len(BENCH):]}  {r.get("keys") or "Numbered"}  {under(r["machine"].get("mem_limit_bytes") or 0)}  {", ".join(f"{z:,}" for z in sizes if z)} keys  {len(arms_ - {"floor"})} arms'
              + ('  nobarrier: no sync of it flushed the device' if 'nobarrier' in fs else ''))
    for part in (beside_faster, random_ids, design, readme, arms, suite, inventory):
        try:
            part()
        except Exception as e:  # a part that fails is said, and the next one runs
            loud(f'{part.__name__} stopped: {type(e).__name__}: {e}')
            traceback.print_exc(file=sys.stdout)
    print('\n## In short')
    for v in ('DIFFERS', 'DOES NOT HOLD', 'LOOK', 'NAMES NO', 'no cell', 'MATCH', 'HOLDS', 'stands on its own', 'no figure', 'the text has no such figure now'):
        got = [x for x in RESULT if x[5].startswith(v)]
        print(f'  {v}: {len(got)}')
        if v in ('DIFFERS', 'DOES NOT HOLD', 'LOOK', 'NAMES NO', 'no cell'):
            for t, at, what, txt, rows, verdict, cell in got:
                print(f'      {at} {t}: {what}: the text has <<{txt}>>; the rows give {str(rows)[:170]}')
    lack, alike = {}, {}
    for m in set(MISSING):
        arm, cell, where = m.split(', ', 2)
        lack.setdefault((arm, where), set()).add(cell)
    for (arm, where), cells in sorted(lack.items()):
        alike.setdefault((arm, frozenset(cells)), []).append(where)
    print(f'  cells asked for that the rows lack: {len(set(MISSING))}')
    for (arm, cells), where in alike.items():
        print(f'      {arm}, ' + (next(iter(cells)) if len(cells) == 1 else f'{len(cells)} quantities') + ': ' + '; '.join(where))
    print(f'  !! lines: {len(LOUD)}')
    for x in LOUD:
        print(f'      {x}')
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except BrokenPipeError:
        sys.exit(0)
