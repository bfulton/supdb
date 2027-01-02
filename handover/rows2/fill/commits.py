#!/usr/bin/env python3
"""commits.py SHORT [LIMITED[,LIMITED...]]: the figures seven items of ROADMAP.md, "Cells a comparator wins", take from the rows.

    The slowest commits beside a reader                 An open that reads what it needs
    The reader beside a writer under a bound            The wait for the device at the reopening of a store that synced nothing
    The mixes beside FASTER                             The forms stood down through point operations
    Point reads from cold caches beside FASTER's

SHORT is the commit of the rows in memory, LIMITED the one of the rows under a memory limit where it is another. Several with commas: of each
size, kind of keys and limit the newest row of them is read, as the roadmap's opening defines "the bounded rows"; '*' is every commit. (The
text of 2 January 2027 rests on `commits.py 6bee8d8 2a8b72d,6bee8d8`.) In the environment RUNS=DIR reads the rows of DIR/full and DIR/ooc in
place of bench/runs/, and DOC=FILE another copy of the roadmap.

For each item: the sentences as the document has them now, each figure or claim in <<...>> with its number, and under each number what
the text says, what the rows give and every cell behind it. Nothing is written; a cell that is missing is printed as missing."""
import glob
import json
import math
import os
import re
import statistics as st
import sys
import textwrap
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from rows import BENCH, RATE, Rows, faster_arm  # noqa: E402

DOC = os.environ.get('DOC', '/home/user/supdb/ROADMAP.md')
RUNS = os.path.abspath(os.environ.get('RUNS', BENCH + 'runs'))
K, M, GIB = 1000, 1000 * 1000, 2**30
MEMORY, LIMITS = [10 * K, 30 * K, 100 * K, 300 * K, M, 3 * M], [GIB, GIB * 5 // 4]
LIMITED_SIZES = [3 * M, 10 * M]
KEYS = {'n': 'numbers', 'i': 'ids'}
LIMIT = {0: 'in memory', GIB: '1 GiB', GIB * 5 // 4: '1.25 GiB'}
LEGEND = """Each cell: the median of the first arm over the median of the second (the lowest round's ratio-the highest round's), then the suite's own word
for Supdb there (bench/src/cells.rs: the geometric mean of the rounds' ratios, more than 1.05 either way, and no round more than a twentieth
the other way): W won, w won on average with a round lost, = level, l lost on average with a round won, L lost. `mean` is that geometric mean.
Of two arms of Supdb's the word is the first one's. A figure or claim the rows still give is said to be as the text has it; one they do not is starred."""


# ------------------------------------------------------------------ the cells

def geo(v):
    return math.exp(sum(map(math.log, v)) / len(v))


def word(up, ours, theirs):
    """`cells::standing`'s rule, W w = l L, or ? where the samples are not the same rounds"""
    if len(ours) != len(theirs) or not all(ours) or not all(theirs):
        return '?'
    f = [(o / t if up else t / o) for o, t in zip(ours, theirs)]
    g = geo(f)
    if g > 1.05:
        return 'W' if min(f) >= .95 else 'w'
    if 1 / g > 1.05:
        return 'L' if max(f) <= 1 / .95 else 'l'
    return '='


class Cell:
    """One arm over another in one row: `med` the medians' ratio, `lo` and `hi` the rounds' lowest and highest, `mean` the rounds'
    geometric mean, `word` the suite's word for Supdb, `file` the row."""

    def __init__(self, x, y, file, up, ours_first):
        ok = [(u, v) for u, v in zip(x, y) if u and v]
        mine, other = [u for u in x if u is not None], [v for v in y if v is not None]
        r = [u / v for u, v in ok]
        self.med, self.lo, self.hi, self.mean, self.n = st.median(mine) / st.median(other), min(r), max(r), geo(r), len(r)
        self.uneven = not len(x) == len(y) == len(r)
        self.word = word(up, x, y) if ours_first else word(up, y, x)
        self.file, self.others = file, []


class Source:
    """The rows in memory of one commit, and under a limit the newest rows of one or more."""

    def __init__(self, short, limited):
        self.mem = Rows(short, limited[0], RUNS)
        self.lim = [self.mem] + [Rows('no-such-commit', c, RUNS) for c in limited[1:]]
        self.limited, self._old = limited, None

    def rows(self):
        """[(path, row)], each once"""
        return sorted({p: r for s in self.lim for p, r in s.rows}.items())

    def both(self, a, c, w, q, z, k, b):
        """[(the samples of a, those of c, the row)] of every row that holds both, the newest first"""
        out = {}
        for r in self.lim if b else [self.mem]:
            x, y = (r.d.get((k, b, z, arm, w, q)) or {} for arm in (a, c))
            out.update({p: (x[p], y[p], p) for p in x if p in y})
        return [out[p] for p in sorted(out, key=os.path.basename, reverse=True)]

    def older(self, a, c, w, q, z, k, b):
        """The same of the rows under a limit of any commit, for a cell the asked commits lack."""
        if self._old is None:
            self._old = []
            for p in sorted(glob.glob(RUNS + '/ooc/*.json'), key=os.path.basename, reverse=True)[:24]:
                r = json.load(open(p))
                of = ('i' if r.get('keys') == 'Ids' else 'n', r['machine'].get('mem_limit_bytes') or 0)
                self._old.append((p, of, {(m.get('size'), m['arm'], m['workload'], m['quantity']): m['samples']
                                          for m in r['measurements'] if m['workload'] == 'beside-rewrite'}))
        return [(d[z, a, w, q], d[z, c, w, q], p) for p, of, d in self._old if of == (k, b) and (z, a, w, q) in d and (z, c, w, q) in d]

    def cell(self, a, c, w, q, z, k, b=0, older=False):
        """The cell in the newest row that holds it, with those of the other rows that do in `others`, or None"""
        if not a or not c:
            return None
        v = [Cell(x, y, p, RATE(q), a.startswith('supdb')) for x, y, p in (self.older if older else self.both)(a, c, w, q, z, k, b)
             if any(u and t for u, t in zip(x, y))]
        if not v:
            return None
        v[0].others = v[1:]
        return v[0]


class Grid:
    """One ratio at every size and both kinds of keys, in memory or under each limit."""

    def __init__(self, src, a, c, w, q, says, limited=False):
        self.a, self.c, self.w, self.q, self.says, self.limited, self.src = a, c, w, q, says, limited, src
        self.sizes = LIMITED_SIZES if limited else MEMORY
        self.bounds = LIMITS if limited else [0]
        self.at = {(k, b, z): src.cell(a, c, w, q, z, k, b) for k in KEYS for b in self.bounds for z in self.sizes}

    def get(self, z, k, b=0):
        return self.at.get((k, b, z))

    def cells(self, sizes=None, keys='ni', bounds=None):
        """[((keys, bound, size), cell)] of those there are"""
        return [(i, c) for i, c in self.at.items()
                if c and (sizes is None or i[2] in sizes) and i[0] in keys and (bounds is None or i[1] in bounds)]

    def name(self):
        return f'{self.a} / {self.c}  {self.w}:{self.q}  ({self.says})'

    def lines(self):
        show, wide = f'{{:<{31 if self.limited else 23}}}', 21 if self.limited else 11
        out = [self.name(), (' ' * wide + ''.join(show.format(f'{z:,}') for z in self.sizes)).rstrip()]
        for b in self.bounds:
            for k in KEYS:
                row = f'  {KEYS[k] + (", " + LIMIT[b] if b else ""):<{wide - 2}}'
                for z in self.sizes:
                    c = self.at[k, b, z]
                    row += show.format(fmt(c, mean=self.limited) if c else 'missing')
                out.append(row.rstrip())
        row = lambda c: os.path.basename(c.file)[:-5]
        for (k, b, z), c in self.cells():
            what = f'{KEYS[k]}, {LIMIT[b]}, {z:,}'
            out += [f'  an older row of those asked for has {what} too: {fmt(o, mean=True)} ({row(o)})' for o in c.others]
            out += [f'  {what}: {c.n} rounds of one arm and the other, and not every round of both'] if c.uneven else []
        for (k, b, z), c in self.at.items():
            old = None if c or not b else self.src.cell(self.a, self.c, self.w, self.q, z, k, b, older=True)
            if old:
                out.append(f'  missing at {",".join(self.src.limited)}: {KEYS[k]}, {LIMIT[b]}, {z:,}; the newest row of any commit has '
                           f'{fmt(old, mean=True)} ({row(old)})')
        return out

    def rows(self):
        """Which row each cell under a limit is read from"""
        used = {}
        for (k, b, z), c in self.cells():
            used.setdefault(os.path.basename(c.file)[:-5], []).append(f'{KEYS[k]}, {LIMIT[b]}, {z:,}')
        return tuple(f'  the row {f}: {"; ".join(v)}' for f, v in sorted(used.items())) if self.limited else ()


def num(x):
    return f'{x:.2f}' if x < 10 else f'{x:.1f}' if x < 100 else f'{x:.0f}'


def fmt(c, mean=False):
    return f'{num(c.med)} ({num(c.lo)}-{num(c.hi)}){" mean " + num(c.mean) if mean else ""} {c.word}'


def size(z):
    return 'no size' if z is None else f'{z:,}'


def span(grids, sizes=None, keys='ni', bounds=None, by='med', turn=None):
    """(lowest, highest) of the cells of one grid or several, `turn` applied to each; (None, None) where there is none"""
    grids = grids if isinstance(grids, (list, tuple)) else [grids]
    v = [getattr(c, by) for g in grids for _, c in g.cells(sizes, keys, bounds)]
    v = [turn(x) for x in v] if turn else v
    return (min(v), max(v)) if v else (None, None)


def rng(lo, hi, unit='', show=num):
    if lo is None:
        return 'missing'
    return f'{show(lo)} to {show(hi)}{unit}'


def since(grids, pred, keys='ni'):
    """The smallest size from which `pred` holds at every size there is, in every grid and kind of keys; None where it holds nowhere at the top."""
    grids = grids if isinstance(grids, (list, tuple)) else [grids]
    s = None
    for z in reversed(grids[0].sizes):
        c = [g.get(z, k) for g in grids for k in keys]
        c = [x for x in c if x]
        if not c:
            continue
        if not all(pred(x) for x in c):
            break
        s = z
    return s


def until(grids, pred, keys='ni'):
    """The largest size to which `pred` holds at every size there is, from the smallest; None where it does not hold there."""
    grids = grids if isinstance(grids, (list, tuple)) else [grids]
    s = None
    for z in grids[0].sizes:
        c = [x for x in (g.get(z, k) for g in grids for k in keys) if x]
        if not c:
            continue
        if not all(pred(x) for x in c):
            break
        s = z
    return s


def holes(*grids):
    """How many of the cells the text speaks of the rows lack: those of three million keys at the most under a limit"""
    each = [g for a in grids for g in getattr(a, 'grids', [a])]
    return sum(c is None for g in each for (k, b, z), c in g.at.items() if not (g.limited and z > 3 * M))


lost = lambda c: c.word in 'lL'
won = lambda c: c.word in 'wW'


def throughout(grids, pred, what):
    """Whether `pred` holds in every cell of the grids: the words of it and whether it does, None where it holds in all there are and some are missing"""
    cells = [(g, i, c) for g in grids for i, c in g.cells()]
    bad = [f'{g.a} {g.w}:{g.q} {KEYS[k]} {z:,}: {fmt(c)}' for g, (k, _, z), c in cells if not pred(c)]
    if not cells:
        return 'missing', None
    if bad:
        return f'NOT {what} in {len(bad)} of {len(cells)} cells: ' + '; '.join(bad), False
    return f'{what} in each of the {len(cells)} cells there are, the medians at {rng(*span(grids))}', None if holes(*grids) else True


def starts(grids, pred):
    """For a claim "from N keys": the size from which `pred` holds, and a judge of the text's words"""
    at = since(grids, pred)
    some = any(g.cells() for g in (grids if isinstance(grids, (list, tuple)) else [grids]))
    return f'from {size(at)}' if some else 'missing', lambda s: size_in(s) == at if some else None


# ------------------------------------------------------------------ the numbers a phrase of the text holds

UNITS = dict(zip('a an one two three four five six seven eight nine ten eleven twelve'.split(), [1, 1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]))
PARTS = {'half': 2, 'third': 3, 'quarter': 4, 'fifth': 5, 'sixth': 6, 'seventh': 7, 'eighth': 8, 'ninth': 9, 'tenth': 10, 'twelfth': 12, 'twentieth': 20}
_U, _P = '|'.join(sorted(UNITS, key=len, reverse=True)), '|'.join(PARTS)
NUMBER = re.compile(rf"(?P<digits>\d[\d,]*)(?P<frac>\.\d+)?|\b(?P<h>{_U}) and a half\b|\b(?P<hundred>{_U}) hundred\b|\b(?P<of>{_U}) (?P<part>{_P})s?\b"
                    rf"|\b(?P<again>half again)\b|\b(?P<half>half)\b|\b(?P<twice>twice)\b|\b(?P<unit>one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve)\b", re.I)


def numbers(s):
    """[(value, decimals)] of a phrase, decimals None for a number in words"""
    out = []
    for m in NUMBER.finditer(s):
        g = {k: v.lower() for k, v in m.groupdict().items() if v}
        if 'digits' in g:
            out.append((float(g['digits'].replace(',', '') + g.get('frac', '')), len(g.get('frac', '.')) - 1))
        elif 'h' in g:
            out.append((UNITS[g['h']] + .5, None))
        elif 'hundred' in g:
            out.append((UNITS[g['hundred']] * 100., None))
        elif 'part' in g:
            out.append((UNITS[g['of']] / PARTS[g['part']], None))
        elif 'again' in g:
            out.append((1.5, None))
        elif 'half' in g:
            out.append((.5, None))
        elif 'twice' in g:
            out.append((2., None))
        else:
            out.append((float(UNITS[g['unit']]), None))
    return out


def size_in(s):
    """The store size a phrase names: 30,000; a million; three hundred thousand"""
    m = re.search(r'\d[\d,]{3,}', s)
    if m:
        return int(m.group().replace(',', ''))
    m = re.search(rf'\b({_U})((?: (?:hundred|thousand|million))+)', s)
    if not m:
        return None
    v = UNITS[m.group(1)]
    for w in m.group(2).split():
        v *= {'hundred': 100, 'thousand': K, 'million': M}[w]
    return v


def near(v, d, x):
    """Whether x is the text's v: where x rounds to it at the text's decimals, or for a number in words within a tenth of it, and to twelve nearer to it
    than to the next whole number (to the next half, of one and a half)"""
    return x is not None and abs(x - v) <= (.5 * 10**-d + 1e-9 if d is not None else min(.1 * v, math.inf if v > 12 else .5 if v == int(v) else .25))


def agrees(phrase, values):
    """Whether the phrase's numbers are these, each at the precision the text has it in (`near`). One number in the text for two values stands for both, so
    both have to be it. None where it cannot be told."""
    t = numbers(phrase)
    if not t or any(v is None for v in values):
        return None
    if re.match(r'(?:nearly|almost|under|less than) ', phrase) and max(values) > t[-1][0] or re.match(r'(?:over|above|more than) ', phrase) and min(values) < t[0][0]:
        return False
    if len(t) == 1 and len(values) == 2:
        return all(near(*t[0], x) for x in values)
    if len(t) != len(values):
        return None
    return all(near(v, d, x) for (v, d), x in zip(t, values))


# ------------------------------------------------------------------ the document

class Item:
    """One item of the roadmap: its text with the line breaks out, where each character stands, and the figures found in it."""

    def __init__(self, title):
        self.title, self.figs, self.more = title, [], []
        doc = open(DOC).read()
        m = re.search(r'^- \*\*' + r'\s+'.join(map(re.escape, title.split())) + r'\.?\*\*', doc, re.M)
        self.found = bool(m)
        self.text, self.line, self.start = '', [], 0
        if not m:
            return
        end = re.search(r'^(?:- \*\*|#)', doc[m.end():], re.M)
        end = m.end() + end.start() if end else len(doc)
        self.start = doc.count('\n', 0, m.start()) + 1
        n, gap = self.start + doc.count('\n', m.start(), m.end()), False
        for ch in doc[m.end():end]:
            if ch.isspace():
                n += ch == '\n'
                gap = True
                continue
            if gap and self.text:
                self.text += ' '
                self.line.append(n)
            gap = False
            self.text += ch
            self.line.append(n)

    def sentences(self):
        """[(start, end)] in the text"""
        cuts = [0] + [m.end() for m in re.finditer(r'(?<=\.) (?=[A-Z`])', self.text)] + [len(self.text)]
        return [(a, b) for a, b in zip(cuts, cuts[1:]) if b > a]

    def figure(self, pattern, what, gives='', same=None, grids=(), note='', own=''):
        """One figure or claim: `pattern` finds it in the text, its group f the words of it; `gives` what the rows give, or a function of
        the words that returns (what, whether it is the text's); `same` whether it is the text's, or a function of the words."""
        m = re.search(pattern, self.text) if self.text else None
        said = m.group('f') if m else None
        try:
            if callable(gives):
                gives, same = gives(said or '')
            elif callable(same):
                same = same(said or '') if said else None
        except Exception as e:  # a figure that cannot be computed is said and ends nothing
            gives, same = f'could not be computed: {e!r} at line {traceback.extract_tb(e.__traceback__)[-1].lineno}', None
        self.figs.append(dict(at=m.span('f') if m else None, line=self.line[m.start('f')] if m else None, said=said, what=what, gives=gives, same=same, grids=list(grids), note=note, own=own,
                              pattern=pattern))

    def done(self, pattern, what, grids, sizes=None):
        """The item's "Done when", read from the rows: still to do where the suite's word for a cell of it is lost"""
        out, left, all_ = [], 0, 0
        for g in grids:
            c = [x for i, x in g.cells(sizes)]
            n = sum(map(lost, c))
            out.append(f'{g.a} / {g.c} {g.w}:{g.q}{" under a limit" if g.limited else ""} {n} of {len(c)}')
            left, all_ = left + n, all_ + len(c)
        gives = 'missing' if not all_ else ('NOT YET: ' if left else 'MET BY THESE ROWS, so the item can be closed once two sittings say so: ') \
            + f'{left} of {all_} cells lost by the suite\'s word' + (' (' + '; '.join(out) + ')' if len(out) <= 8 else '')
        self.figure(pattern, what, gives, None if not all_ else bool(left), grids)

    def extra(self, title, grids):
        self.more.append((title, grids))

    def print(self, count):
        print('\n' + '=' * 150)
        print(f'## {self.title} [ROADMAP.md:{self.start if self.found else "?"}]')
        if not self.found:
            print(f'\n!!!!! THE ITEM IS NOT FOUND in {DOC}: no "- **{self.title}" there. Its figures are computed all the same.')
        for n, f in enumerate(self.figs, 1):
            f['n'] = n
        shown, here = {}, []
        for a, b in self.sentences():
            mine = [f for f in self.figs if f['at'] and a <= f['at'][0] < b]
            s, last = '', a
            for f in sorted(mine, key=lambda f: f['at']):
                x, y = f['at']
                if x < last:
                    continue
                s += self.text[last:x] + f'<<{self.text[x:y]}>>[{f["n"]}]'
                last = y
            s += self.text[last:b]
            lines = self.line[a], self.line[b - 1]
            where = f'ROADMAP.md:{lines[0]}' + (f'-{lines[1]}' if lines[1] != lines[0] else '')
            print('\n' + textwrap.fill(f'[{where}] {s.strip()}', 150, break_long_words=False, break_on_hyphens=False))
            left = self.text[a:b]
            for f in mine:
                left = left.replace(self.text[slice(*f['at'])], ' ')
            left = re.findall(r'\d+(?:\.\d+)? to \d+(?:\.\d+)?%?|\d+\.\d+(?! GiB)|\d+%', re.sub(r'`[^`]*`|1 and 1\.25 GiB|\bp\d+(?:\.\d+)?\b', ' ', left))
            if left:
                print(f'    !!!!! NUMBERS IN THIS SENTENCE THAT NO FIGURE OF THE SCRIPT COVERS: {"; ".join(left)}')
            elif not mine:
                print('    (no figure of a row)')
            for f in sorted(mine, key=lambda f: f['n']):
                self.show(f, shown, count)
                here.append(f['n'])
        gone = [f for f in self.figs if not f['at']]
        if gone:
            print('\n!!!!! NOT FOUND IN THE TEXT: the words of these figures are not in the item as it stands. What the rows give:')
            for f in gone:
                print(f'    looked for: {f["pattern"]}')
                self.show(f, shown, count)
        own = [x for x in re.findall(r'`([^`]+)`', self.text) if ' ' in x or re.fullmatch(r'[0-9a-f]{7,9}', x)]
        if own and any(f['own'] for f in self.figs):
            print('\n' + textwrap.fill(f'  The commands and commits the item names: {"; ".join(own)}', 150, subsequent_indent='      ', break_long_words=False, break_on_hyphens=False))
        for title, grids in self.more:
            print(f'\n  Not in the text: {title}')
            self.tables(grids, shown, 'above')

    def show(self, f, shown, count):
        print(f'\n  [{f["n"]}] {f["what"]}')
        if f['own']:
            print(f'      the text: {f["said"]}' + (f'  (line {f["line"]})' if f['at'] else ''))
            print(textwrap.fill(f'      STANDS ON ITS OWN, not from the rows: {f["own"]}', 150, subsequent_indent=' ' * 12, break_long_words=False, break_on_hyphens=False))
            count.setdefault('stands on its own', []).append((self.title, f))
            return
        word, lack = {True: 'as the text has it', False: 'NOT as the text has it', None: 'to be read by eye'}[f['same']], holes(*f['grids'])
        if f['same'] is None and lack:
            word = 'cannot be told: cells are missing'
        if f['said'] is None:
            word = 'not in the text'
        print(f'      the text: {f["said"]}' + (f'  (line {f["line"]})' if f['at'] else ''))
        print(textwrap.fill(f'      the rows: {f["gives"]}', 150, subsequent_indent=' ' * 16, break_long_words=False, break_on_hyphens=False))
        print(f'      {"***** " if f["same"] is False else ""}{word}' + (f' ({lack} of the cells below are missing)' if lack else '')
              + (' *****' if f['same'] is False else ''))
        if f['note']:
            print(textwrap.fill(f'      note: {f["note"]}', 150, subsequent_indent=' ' * 12, break_long_words=False, break_on_hyphens=False))
        count.setdefault(word + (', over the cells there are' if lack and f['same'] is not None else ''), []).append((self.title, f))
        self.tables(f['grids'], shown, f['n'])

    def tables(self, grids, shown, n):
        """Each grid's cells, once in an item"""
        seen = [g for g in grids if id(g) in shown]
        if seen:
            print(f'        the cells: under {", ".join(sorted({f"[{shown[id(g)]}]" for g in seen}))}')
        for g in grids:
            if id(g) in shown:
                continue
            shown[id(g)] = n
            for line in g.lines():
                print('        ' + line)
            if g.rows() and g.rows() in shown:
                print(f'          the rows: as in the table under [{shown[g.rows()]}]')
            elif g.rows():
                shown[g.rows()] = n
                print('\n'.join('        ' + x for x in g.rows()))


def pick(template, n, group=r'.{1,40}?'):
    """The template with its n-th <> the figure and every other one skipped"""
    parts, out = template.split('<>'), ''
    for i, p in enumerate(parts):
        out += p
        if i < len(parts) - 1:
            out += f'(?P<f>{group})' if i == n else f'(?:{group})'
    return out


SIZE = r'[\w,]+(?: (?:hundred|thousand|million))*'


# ------------------------------------------------------------------ the items

def said4(text, template, n):
    """The words of the template's n-th figure in the text"""
    m = re.search(pick(template, n, r'[\w.]+(?: [\w.]+){0,3}?'), text)
    return m.group('f') if m else ''


def slowest_commits(S):
    """The slowest commits beside a reader"""
    I = Item('The slowest commits beside a reader')
    w, held = 'beside-rewrite', faster_arm(S.mem)
    G = lambda a, c, q, says, **kw: Grid(S, a, c, w, q, says, **kw)
    p99 = G('supdb', 'rocksdb-tuned', 'commit_p99_us', "above 1: Supdb's p99 of a commit is the longer")
    p999 = G('supdb', 'rocksdb-tuned', 'commit_p999_us', "above 1: Supdb's p99.9 of a commit is the longer")
    lim999 = G('supdb', 'rocksdb-tuned', 'commit_p999_us', "above 1: Supdb's p99.9 of a commit is the longer", limited=True)
    lim99 = G('supdb', 'rocksdb-tuned', 'commit_p99_us', "the p99 there, which the text does not quote", limited=True)
    writes = G('supdb', 'rocksdb-tuned', 'updates_per_s', "above 1: Supdb's writer is the faster")
    small = G('supdb', 'rocksdb-tuned-smallbuffers', 'updates_per_s', "above 1: Supdb's writer is the faster")
    reads = G('supdb', 'rocksdb-tuned', 'reads_per_s', "above 1: Supdb's reader is the faster")
    nocache = G('supdb-nocache', 'rocksdb-tuned', 'commit_p99_us', "above 1: supdb-nocache's p99 is the longer")
    against = G('supdb-nocache', 'supdb', 'commit_p99_us', "below 1: without the block cache the p99 is the shorter")
    f99 = G('faster', held, 'commit_p99_us', "below 1: FASTER's p99 of a commit is the shorter")
    f999 = G('faster', held, 'commit_p999_us', "above 1: FASTER's p99.9 of a commit is the longer")
    freads = G('faster', held, 'reads_per_s', "above 1: FASTER's reader is the faster")

    lo, hi = span(p99)
    behind = [f'{KEYS[k]} {z:,}' for (k, b, z), c in p99.cells() if c.med <= 1]
    I.figure(r"in memory a p99 of (?P<f>.{1,40}?) times its", "the p99 of a commit beside-rewrite, supdb over rocksdb-tuned in memory: its range over "
             'every size and both kinds of keys', rng(lo, hi), lambda s: agrees(s, (lo, hi)), [p99],
             f'it is not the longer at {", ".join(behind)}' if behind else '')

    def longest(s):
        top = {k: max(((c.med, z) for (_, _, z), c in p99.cells(keys=k)), default=(None, None)) for k in KEYS}
        if not p99.cells():
            return 'missing', None
        return ('the longest at ' + ', '.join(f'{size(z)} over {KEYS[k]}' + (f' ({num(v)})' if v else '') for k, (v, z) in top.items()),
                size_in(s) and all(z == size_in(s) for _, z in top.values()))
    I.figure(rf"times its, (?P<f>longest at {SIZE} keys)", 'where that is the longest', longest, grids=[p99])

    def below(s):
        at = [z for z in MEMORY if all(lost(c) for _, c in p999.cells([z])) and p999.cells([z])]
        top = size_in(s)
        if not p999.cells():
            return 'missing', None
        rest = '; '.join(f'at {z:,} ' + ' and '.join(f'{num(c.med)} over {KEYS[k]}' for (k, _, _), c in p999.cells([z])) for z in MEMORY if z not in at)
        return (f'the p99.9 is the longer over both kinds of keys at {", ".join(f"{z:,}" for z in at) or "no size"}' + (f'; {rest}' if rest else ''),
                top and at == [z for z in MEMORY if z < top and p999.cells([z])])
    I.figure(rf"(?P<f>below {SIZE} keys) a p99\.9", "where the p99.9 is the longer in memory", below, grids=[p999])

    top = size_in((re.search(rf'below ({SIZE}) keys a p99\.9', I.text) or [0, 'three million'])[1])
    lo3, hi3 = span(p999, [z for z in MEMORY if z < top])
    I.figure(r"a p99\.9 of (?P<f>up to .{1,40}?) times\.", f'the p99.9 of a commit, supdb over rocksdb-tuned in memory, below {top:,} keys: the greatest',
             f'up to {num(hi3)} (from {num(lo3)})' if hi3 else 'missing', lambda s: agrees(s, (hi3,)), [p999])

    four = r"the p99\.9 is <> and <> times its over consecutive numbers, and <> and <> times over random ids"
    for n, (k, b) in enumerate([('n', GIB), ('n', GIB * 5 // 4), ('i', GIB), ('i', GIB * 5 // 4)]):
        c = lim999.get(3 * M, k, b)
        I.figure(pick(four, n, r'[\w.]+(?: [\w.]+){0,3}?'), f'the p99.9 of a commit, supdb over rocksdb-tuned, three million keys under {LIMIT[b]}, {KEYS[k]}',
                 f'{num(c.mean)} by the geometric mean of the {c.n} rounds, as the text of 2 January 2027 has these four; {num(c.med)} by the medians, as the item\'s other '
                 f'figures are' if c else 'missing', lambda s, c=c: agrees(s, (c.mean,)) if c else None, [lim999] if n else [lim999, lim99],
                 'the medians would have the text\'s figure here' if c and not agrees(said4(I.text, four, n), (c.mean,)) and agrees(said4(I.text, four, n), (c.med,)) else '')

    lo, hi = span(writes)
    I.figure(r"Supdb's writer runs at (?P<f>.{1,40}?) times `rocksdb-tuned`'s rate", "the rewrite's updates a second, supdb over rocksdb-tuned in memory: "
             'its range over every size and both kinds of keys', rng(lo, hi), lambda s: agrees(s, (lo, hi)), [writes])

    def level(s):
        top = size_in(s) or 100 * K
        near, past = [c for _, c in small.cells([z for z in MEMORY if z <= top])], [c for _, c in small.cells([z for z in MEMORY if z > top])]
        if not near:
            return 'missing', None
        mean, a = geo([c.med for c in near]), ''
        for z in MEMORY:
            if small.cells([z]):
                a += f'{z:,}: {num(geo([c.med for _, c in small.cells([z])]))}; '
        return (f'to {top:,} keys {num(min(c.med for c in near))} to {num(max(c.med for c in near))}, {num(mean)} on average, by the suite\'s word '
                f'{"".join(c.word for c in near)}; above {rng(*((min(c.med for c in past), max(c.med for c in past)) if past else (None, None)))}. On average by '
                f'size: {a.rstrip("; ")}', bool(abs(math.log(mean)) <= math.log(1.05) and (not past or all(won(c) for c in past))))
    I.figure(rf"(?P<f>level with `rocksdb-tuned-smallbuffers`'s to {SIZE} keys)", "to what size supdb's writer is level with rocksdb-tuned-smallbuffers's", level,
             grids=[small])

    lo, hi = span(reads)
    I.figure(r"and its reader at (?P<f>.{1,40}?) times `rocksdb-tuned`'s", 'the reads a second beside the rewrite, supdb over rocksdb-tuned in memory: its range '
             'over every size and both kinds of keys', rng(lo, hi), lambda s: agrees(s, (lo, hi)), [reads])

    gives, same = throughout([writes, reads], won, "ahead of rocksdb-tuned's")
    I.figure(r"`rocksdb-tuned`'s, (?P<f>at every size)", 'writer and reader both ahead of rocksdb-tuned at every size', gives, same, [writes, reads])

    def shorter(s):
        at = [z for z in MEMORY if nocache.cells([z]) and all(c.med < 1 for _, c in nocache.cells([z]))]
        if not nocache.cells():
            return 'missing', None
        return (f"supdb-nocache's p99 is under rocksdb-tuned's over both kinds of keys at {', '.join(f'{z:,}' for z in at) or 'no size'}; its p99 over supdb's: "
                + ', '.join(f'{z:,}: ' + '/'.join(num(c.med) for _, c in against.cells([z])) for z in MEMORY if against.cells([z])),
                size_in(s) and at == [size_in(s)])
    I.figure(rf"the p99 is (?P<f>the shorter at {SIZE} keys)", "where supdb-nocache's p99 is the shorter beside rocksdb-tuned's", shorter, grids=[nocache, against])

    gives, same = starts(f99, lost)
    past = [z for z in MEMORY if z >= (size_in((re.search(rf"of Supdb's p99 from ({SIZE}) keys", I.text) or ['', ''])[1]) or 100 * K)]
    lo, hi = span(f99, past)
    I.figure(r"FASTER's commits there have (?P<f>.{1,40}?) of Supdb's p99", f"FASTER's p99 of a commit over {held}'s from {min(past):,} keys, in memory", rng(lo, hi),
             lambda s: agrees(s, (lo, hi)), [f99])
    I.figure(rf"of Supdb's p99 (?P<f>from {SIZE} keys)", "the size from which FASTER's p99 is the shorter over both kinds of keys, by the suite's word",
             gives, same, [f99])
    gives, same = starts(freads, lost)
    past = [z for z in MEMORY if z >= (size_in((re.search(rf"its reader is faster by .{{1,40}}?% from ({SIZE})", I.text) or ['', ''])[1]) or M)]
    lo, hi = span(freads, past, turn=lambda x: 100 * (x - 1))
    I.figure(r"its reader is faster by (?P<f>.{1,40}?%)", f"FASTER's reads a second over {held}'s from {min(past):,} keys, in memory", rng(lo, hi, '%', lambda x: f'{x:.0f}'),
             lambda s: agrees(s, (lo, hi)), [freads])
    I.figure(rf"its reader is faster by .{{1,40}}?% (?P<f>from {SIZE})", "the size from which FASTER's reader leads over both kinds of keys, by the suite's word",
             gives, same, [freads])
    I.done(r"(?P<f>Done when the p99 and p99\.9 of a commit read level or ahead of `rocksdb-tuned`'s)", "the item's end: each p99 and p99.9 level or ahead of rocksdb-tuned's",
           [p99, p999, lim99, lim999])
    I.extra("FASTER's p99.9 of a commit there, where the sentence speaks of its p99 alone", [f999])
    return I


def reader_under_a_bound(S):
    """The reader beside a writer under a bound: pairings of its own, nothing of the rows"""
    I = Item('The reader beside a writer under a bound')
    one = '`sh bench/scripts/pair.sh supdb supdb-nocache 3000000 --bound 1073741824 --passes load,lag,beside --reps 24` at `4b7543413`'
    for p, what, own in (
            (r"beside a rewrite are (?P<f>.{1,40}?) of `supdb-nocache`'s", "the default's point reads beside a rewrite over supdb-nocache's, two sittings", one),
            (r"in two sittings, (?P<f>[\d.]+) in the worst pair", 'the worst pair of each sitting', one),
            (r"its commits' p99\.9 is (?P<f>.{1,40}?) times that arm's", "its commits' p99.9 over that arm's", one),
            (r"Its updates are (?P<f>[\d.]+) in both", 'its updates', one),
            (r"`--passes beside`, (?P<f>.{1,40}?), and", 'its reads without the burst', 'the same with `--passes beside`'),
            (r"`--passes load,beside`, (?P<f>[\d.]+)\)", 'its reads without the burst, after a load', 'the same with `--passes load,beside`'),
            (r"in six pairs, they are (?P<f>.{1,40}?), unresolved", "its reads beside lmdb-nordahead's", '"in the same shape, in six pairs": the command above with that arm'),
            (r"each merge reads about (?P<f>\d+ MB) of its inputs", 'what a merge reads of its inputs', 'the `bench ab` commands two sentences on, at `4b7543413`'),
            (r"the default's reads are (?P<f>[\d.]+) of that arm's", "its reads over supdb-nozpages's", '`bench ab --arms supdb,supdb-nozpages --size 3000000 --bound '
             '1073741824 --passes lag,beside --reps 12` at `4b7543413`'),
            (r"reads at (?P<f>about [\d.]+) of `supdb-nocache`'s", "supdb-nozpages's reads over supdb-nocache's", '`--arms supdb-nozpages,supdb-nocache`, the same'),
            (r"with (?P<f>a quarter to a third) of the pairs far slower", 'how many of those pairs', 'the same')):
        I.figure(p, what, own=own)
    G = lambda a, c, q, says: Grid(S, a, c, 'beside-rewrite', q, says, limited=True)
    up = "above 1: the first arm's is the faster"
    I.extra("the same arms in the rows' own pass beside a rewrite, under each limit and not after the burst alone, three rounds a cell", [
        G('supdb', 'supdb-nocache', 'reads_per_s', up), G('supdb', 'supdb-nocache', 'commit_p999_us', 'above 1: the default has the longer tail'),
        G('supdb', 'supdb-nocache', 'updates_per_s', up), G('supdb', 'supdb-nozpages', 'reads_per_s', up), G('supdb-nozpages', 'supdb-nocache', 'reads_per_s', up),
        G('supdb', 'lmdb-nordahead', 'reads_per_s', up)])
    return I


def an_open(S):
    """An open that reads what it needs"""
    I = Item('An open that reads what it needs')
    loads = {'recover': 'after an ordered load', 'recover-shuffled': 'after a shuffled load'}
    G = lambda a, c, w, q, says: Grid(S, a, c, w, q, says)
    slow = 'above 1: Supdb opens the slower, by that many times'
    lmdb = {w: G('supdb', 'lmdb', w, 'open_ms', f'{loads[w]}; {slow}') for w in loads}
    rocks = {w: G('supdb', 'rocksdb-tuned', w, 'open_ms', f'{loads[w]}; {slow}') for w in loads}
    small = {w: G('supdb', 'rocksdb-tuned-smallbuffers', w, 'open_ms', f'commits synced, {loads[w]}; {slow}') for w in loads}
    smallu = {w: G('supdb-nosync', 'rocksdb-tuned-nosync-smallbuffers', w, 'open_ms', f'commits not synced, {loads[w]}; {slow}') for w in loads}
    clmdb = {w: G('supdb', 'lmdb', w, 'cold_open_ms', f'the cold open, {loads[w]}; {slow}') for w in loads}
    crocks = {w: G('supdb', 'rocksdb-tuned', w, 'cold_open_ms', f'the cold open, {loads[w]}; {slow}') for w in loads}
    L = lambda d: list(d.values())

    I.figure(r"An open after a crash is slower than LMDB's (?P<f>at every size)", "the open after a crash, supdb over lmdb", *throughout(L(lmdb), lost, "slower than LMDB's"),
             L(lmdb))
    for w, pat in (('recover', r"by (?P<f>(?:about |nearly |over |more than )?[\w ]+?) times at three million keys after an ordered load"),
                   ('recover-shuffled', r"ordered load and (?P<f>.{1,40}?) after a shuffled one")):
        a, b = (lmdb[w].get(3 * M, k) for k in KEYS)
        v = tuple(c.med if c else None for c in (a, b))
        I.figure(pat, f'the open after a crash, supdb over lmdb at three million keys, {loads[w]}',
                 ' and '.join(f'{num(x)} over {KEYS[k]}' if x else f'missing over {KEYS[k]}' for x, k in zip(v, KEYS)),
                 lambda s, v=v: agrees(s, v), [lmdb[w]])
    I.figure(r"It is faster than `rocksdb-tuned`'s (?P<f>at every size)", 'the open after a crash, supdb over rocksdb-tuned', *throughout(L(rocks), won, "faster than rocksdb-tuned's"),
             L(rocks))

    def more_than(s):
        top = size_in(s) or M
        lo, hi = span(L(rocks), [z for z in MEMORY if z <= top], turn=lambda x: 1 / x)
        t = numbers(s)
        return (f'faster by {rng(lo, hi)} times to {top:,} keys', bool(t and t[0][0] < lo < t[0][0] + 1)) if lo else ('missing', None)
    I.figure(rf"at every size, by (?P<f>more than .{{1,30}}? to {SIZE} keys)", 'by how many times at the least, to that size', more_than, grids=L(rocks))
    lo, hi = span(L(rocks), [3 * M], turn=lambda x: 100 * (1 / x - 1))
    I.figure(r"and by (?P<f>.{1,40}?%) at three million", "by how much at three million keys, over both loads and both kinds of keys", rng(lo, hi, '%', lambda x: f'{x:.0f}'),
             lambda s: agrees(s, (lo, hi)), L(rocks))

    words = {k: ''.join((g.get(z, k).word if g.get(z, k) else '-') for g in L(small) + L(smallu) for z in MEMORY) for k in KEYS}
    tally = lambda k: {'wins': sum(words[k].count(x) for x in 'Ww'), 'level': words[k].count('='), 'loses': sum(words[k].count(x) for x in 'Ll'),
                       'cells': len(words[k]) - words[k].count('-')}
    both = {k: tally(k) for k in KEYS}
    order = 'synced ordered, synced shuffled, unsynced ordered, unsynced shuffled, each from 10,000 to 3,000,000'
    for n, (kind, what) in enumerate((('wins', 'the cells won'), ('cells', 'the cells there are'), ('level', 'the cells level'), ('loses', 'the cells lost'))):
        v = tuple(both[k][kind] for k in KEYS)
        pat = pick(r"it wins <> of the <> cells of each key shape, with commits synced and without, is level in <> and loses <>:", n, r'\w+')
        I.figure(pat, f"{what}, beside RocksDB's small write buffers, with commits synced and without, both loads, every size: by the suite's word, one won or lost on "
                 'average with a round the other way among the won and the lost', f'{v[0]} over numbers and {v[1]} over ids' + (
                     f' (numbers {" ".join(textwrap.wrap(words["n"], 6))}, ids {" ".join(textwrap.wrap(words["i"], 6))}: {order})' if n == 0 else ''),
                 lambda s, v=v: None if holes(*L(small), *L(smallu)) else {'no': 0, 'none': 0}.get(s, int(s) if s.isdigit() else UNITS.get(s)) == v[0] == v[1], L(small) + L(smallu))
    gives, same = starts(L(small), lost)
    past = [z for z in MEMORY if z >= (size_in((re.search(rf"from ({SIZE}) keys it is .{{1,40}}? times slower", I.text) or ['', ''])[1]) or 100 * K)]
    I.figure(rf"(?P<f>from {SIZE} keys) it is .{{1,40}}? times slower", "the size from which supdb's open is the slower beside rocksdb-tuned-smallbuffers's, both loads and both kinds "
             "of keys, by the suite's word", gives, same, L(small))
    lo, hi = span(L(small), past)
    I.figure(r"keys it is (?P<f>.{1,40}?) times slower than `rocksdb-tuned-smallbuffers`'s", f'by how many times from {min(past):,} keys', rng(lo, hi),
             lambda s: agrees(s, (lo, hi)), L(small))

    I.figure(r"A cold open of a closed store trails LMDB's (?P<f>at every size)", 'the cold open, supdb over lmdb', *throughout(L(clmdb), lost, "slower than LMDB's"), L(clmdb))
    gives, same = starts(L(crocks), lost)
    I.figure(rf"RocksDB's (?P<f>from {SIZE}), because", "the size from which the cold open is the slower beside rocksdb-tuned's, both loads and both kinds of keys, by the "
             "suite's word", gives, same, L(crocks))
    own = '`sh bench/scripts/ooc.sh 268435456 --top 10000000 --bottom 10000000 --reps 3 --arms supdb,supdb-keyatopen --passes ...` at `a863b79`'
    I.figure(r"check at first read opens (?P<f>.{1,40}?) times faster", 'the check at first read: its open', own=own)
    I.figure(r"then reads at (?P<f>.{1,40}?) of the rate", 'the check at first read: its reads', own=own)
    I.figure(r"and at (?P<f>.{1,40}?) on mixes A, B and C", 'the check at first read: the mixes', own=own)
    I.figure(r"by the crash adds (?P<f>half again)", 'a merge held at its landing by the crash', 'no row holds such an open and the sentence names no command: it came into the '
             'roadmap with `09cadec04` ("costs over half again an open of the same store with no slot synced and nothing checked")', None)
    csmall = {w: G('supdb', 'rocksdb-tuned-smallbuffers', w, 'cold_open_ms', f'the cold open, {loads[w]}; {slow}') for w in loads}
    I.done(r"(?P<f>both opens read level with RocksDB's, with small write buffers too)", "the item's end: the open after a crash and the cold open level with RocksDB's",
           L(rocks) + L(small) + L(smallu) + L(crocks) + L(csmall))
    I.extra('the open after a crash of the arms that sync nothing', [G('supdb-nosync', c, w, 'open_ms', f'{loads[w]}; {slow}')
                                                                    for c in ('lmdb-nosync-writemap', 'rocksdb-tuned-nosync') for w in loads])
    return I


def the_wait(S):
    """The wait for the device at the reopening of a store that synced nothing: no figure"""
    return Item('The wait for the device at the reopening of a store that synced nothing')


class Average:
    """The mixes at each size together: the average of their ratios and how many are behind. Printed as a grid is."""

    def __init__(self, grids, held):
        self.grids, self.held, self.sizes = grids, held, MEMORY

    def mean(self, z, keys='ni'):
        v = [c.med for g in self.grids for _, c in g.cells([z], keys)]
        return geo(v) if v else None

    def middle(self, z, keys='ni'):
        """The mix in the middle: half of them are further behind"""
        v = [c.med for g in self.grids for _, c in g.cells([z], keys)]
        return st.median(v) if v else None

    def behind(self, z, keys='ni'):
        v = [c for g in self.grids for _, c in g.cells([z], keys)]
        return sum(map(lost, v)), sum(map(won, v)), sum(c.med < 1 for c in v), len(v)

    def rows(self):
        return ()

    def lowest(self, z, k):
        v = [(c.med, g.w) for g in self.grids for _, c in g.cells([z], k)]
        return min(v) if v else None

    def name(self):
        return f'{self.held} / faster: the {len(self.grids)} point mixes together, at each size'

    def lines(self):
        out = [self.name(), ' ' * 42 + ''.join(f'{z:>12,}' for z in self.sizes)]
        for keys, name in (('n', 'numbers'), ('i', 'ids'), ('ni', 'both')):
            m = [self.mean(z, keys) for z in self.sizes]
            out.append(f'  {name + ": geometric mean of the medians":<40}' + ''.join(f'{num(x) if x else "missing":>12}' for x in m))
            m = [self.middle(z, keys) for z in self.sizes]
            out.append(f'  {name + ": the mix in the middle":<40}' + ''.join(f'{num(x) if x else "missing":>12}' for x in m))
        for keys, name in (('n', 'numbers'), ('i', 'ids')):
            b = [self.behind(z, keys) for z in self.sizes]
            out.append(f"  {name + ': behind-ahead, the suite':<40}" + ''.join(f'{f"{x[0]}-{x[1]} of {x[3]}" if x[3] else "missing":>12}' for x in b))
            out.append(f'  {name + ": median under 1":<40}' + ''.join(f'{f"{x[2]} of {x[3]}" if x[3] else "missing":>12}' for x in b))
            low = [self.lowest(z, k) for z in self.sizes for k in keys]
            out.append(f'  {name + ": the furthest behind":<40}' + ''.join(f'{x[1][-9:] if x else "missing":>12}' for x in low))
        return out


def mixes(S):
    """The mixes beside FASTER"""
    I = Item('The mixes beside FASTER')
    held = faster_arm(S.mem)
    says = {'mix100': 'hot keys adjacent, a hundred writes a commit', 'mix100s': 'hot keys scattered, a hundred writes a commit', 'ycsb1': 'an operation a commit'}
    G = {(f, x): Grid(S, held, 'faster', f'{f}-{x}', 'ops_per_s', f'{says[f]}; below 1: FASTER is the faster') for f in says for x in 'ABCDF'}
    every, avg = list(G.values()), Average(list(G.values()), held)
    lo, hi = span(every)
    I.figure(r"in memory at (?P<f>.{1,40}?) of FASTER's rate", f'the point mixes (A, B, C, D and F, in the three families), {held} over faster in memory: the range over every size and '
             'both kinds of keys', rng(lo, hi), lambda s: agrees(s, (lo, hi)), every)

    within = lambda x: abs(math.log(x)) <= math.log(1.05)
    by = lambda v: ', '.join(f'{num(m)} and {num(g)} at {z:,}' for z, (m, g) in v.items())
    of = {z: (avg.middle(z), avg.mean(z)) for z in MEMORY if avg.mean(z)}

    def level(s):
        v = {z: x for z, x in of.items() if z <= (size_in(s) or 300 * K)}
        if not v:
            return 'missing', None
        far, mid = [f'{z:,}' for z, (m, g) in v.items() if not within(g)], [f'{z:,}' for z, (m, g) in v.items() if not within(m)]
        each = {f: {z: geo([c.med for x in 'ABCDF' for _, c in G[f, x].cells([z])]) for z in v if any(G[f, x].cells([z]) for x in 'ABCDF')} for f in says}
        return (f'the mix in the middle and the geometric mean of them all: {by(v)}. The suite\'s five in a hundred is passed by the mean at {", ".join(far) or "no size"}, by the mix in the '
                f'middle at {", ".join(mid) or "no size"}. The mean of each family: ' + '; '.join(f'{says[f]} ' + ', '.join(f'{num(x)} at {z:,}' for z, x in g.items()) for f, g in each.items()),
                not far)
    I.figure(rf"(?P<f>on average level to {SIZE} keys)", 'to what size the mixes are level on average (the geometric mean of them all, within the suite\'s five in a hundred)', level,
             grids=[avg])

    def behind(s):
        v = {z: x for z, x in of.items() if z >= (size_in(s) or M)}
        if not v:
            return 'missing', None
        start = next((z for z in of if all(m < 1 / 1.05 for y, (m, g) in of.items() if y >= z)), None)
        return f'the mix in the middle is behind by more than five in a hundred from {size(start)}; it and the geometric mean: {by(v)}', all(
            max(x) < 1 / 1.05 for x in v.values()) and start == (size_in(s) or M)
    I.figure(rf"(?P<f>behind from {SIZE}), where", 'from what size they are behind on average', behind, grids=[avg])

    def nearly(s):
        v = {z: avg.behind(z) for z in MEMORY if z >= M and avg.behind(z)[3]}
        if not v:
            return 'missing', None
        return ('; '.join(f'at {z:,} {a} of {n} behind by the suite\'s word and {w} ahead, {u} of {n} with a median under 1' for z, (a, w, u, n) in v.items()) or 'missing',
                bool(v) and all(a >= .75 * n for a, w, u, n in v.values()))
    I.figure(r"where (?P<f>nearly every mix) is", 'how many of the mixes are behind from a million keys', nearly, grids=[avg])

    def furthest(s):
        low = {(z, k): avg.lowest(z, k) for z in MEMORY for k in KEYS if avg.lowest(z, k)}
        newest = ('ycsb1-D', 'mix100s-D')
        if not low:
            return 'missing', None
        other = [f'{w} at {z:,} over {KEYS[k]} ({num(v)})' for (z, k), (v, w) in low.items() if w not in newest]
        return (f'the lowest mix is a D of the newest keys (ycsb1-D or mix100s-D) in {len(low) - len(other)} of {len(low)} cells' + (': elsewhere ' + ', '.join(other) if other else ''),
                bool(low) and not other)
    I.figure(r"Furthest behind are (?P<f>the reads of the newest keys \(D\))", 'which mix is the furthest behind', furthest, grids=[avg])
    lo, hi = span(G['ycsb1', 'D'])
    I.figure(r"\(D\): (?P<f>.{1,40}?) at every size with an operation a commit", 'D with an operation a commit, every size and both kinds of keys', rng(lo, hi),
             lambda s: agrees(s, (lo, hi)), [G['ycsb1', 'D']])
    b = size_in((re.search(rf"from ({SIZE}) keys with scattered hot keys", I.text) or ['', ''])[1]) or M
    lo2, hi2 = span(G['mix100s', 'D'], [z for z in MEMORY if z >= b])
    under = span(G['mix100s', 'D'], [z for z in MEMORY if z < b])
    I.figure(rf"a commit, and (?P<f>.{{1,40}}?) from {SIZE} keys with scattered hot keys", f'D with scattered hot keys from {b:,} keys, both kinds of keys', rng(lo2, hi2),
             lambda s: agrees(s, (lo2, hi2)), [G['mix100s', 'D']], f'below {b:,} keys it is {rng(*under)}; by the suite\'s word it is behind from '
             f'{size(since(G["mix100s", "D"], lost))}')
    own = 'docs/measurements.md, "Beside FASTER in memory": `valgrind --tool=callgrind --toggle-collect=FN bench ab --arms supdb-heldinplace,faster --one-process --size 10000 ' \
          '--reps 1 --passes mixes` at `957ef50be`'
    I.figure(r"a get counts (?P<f>\d+ instructions against \d+)", 'instructions of a get, Supdb against FASTER', own=own)
    I.figure(r"a put (?P<f>\d+ against \d+)", 'instructions of a put, Supdb against FASTER', own=own)
    I.done(r"(?P<f>Done when each mix reads level or ahead in both orders at 10,000, 100,000 and 1,000,000 keys)", "the item's end, at those three sizes", every,
           [10 * K, 100 * K, M])
    return I


def forms_stood_down(S):
    """The forms stood down through point operations: pairings of its own"""
    I = Item('The forms stood down through point operations')
    own = '`bench/scripts/pair.sh supdb-heldinplace supdb-heldnoframes SIZE --passes mixes,mixes-scrambled`, `--reps 6` and `3`, at `838493b47`'
    I.figure(r"runs mix F at (?P<f>.{1,40}?) of `supdb-heldinplace`'s rate", 'mix F at 100,000 keys', own=own)
    I.figure(r"and A at (?P<f>.{1,40}?), and at a million", 'mix A at 100,000 keys', own=own)
    I.figure(r"at a million F at (?P<f>[\d.]+ to [\d.]+)", 'mix F at a million keys', own=own)
    return I


def cold_reads(S):
    """Point reads from cold caches beside FASTER's"""
    I = Item("Point reads from cold caches beside FASTER's")
    held = faster_arm(S.mem)
    cold = Grid(S, held, 'faster', 'read-cold', 'reads_per_s', "below 1: FASTER's are the faster")
    warm = [Grid(S, held, 'faster', 'read', f'reads_per_s_{t}t', f'the read pass, {t} thread{"s" if t > 1 else ""}; above 1: Supdb\'s are the faster') for t in (1, 2, 3)]
    z = size_in((re.search(rf"of FASTER's rate at ({SIZE}) keys", I.text) or ['', ''])[1]) or 100 * K
    a, b = (cold.get(z, k) for k in KEYS)
    v = tuple(c.med if c else None for c in (a, b))
    I.figure(r"The suite's pass reads at (?P<f>.{1,40}?) of FASTER's rate", f'read-cold, {held} over faster at {z:,} keys',
             ' and '.join(f'{num(x)} over {KEYS[k]}' if x else f'missing over {KEYS[k]}' for x, k in zip(v, KEYS)), lambda s: agrees(s, v), [cold])
    y = size_in((re.search(rf"thousand keys and .{{1,40}}? from ({SIZE}) on", I.text) or ['', ''])[1]) or 300 * K
    lo, hi = span(cold, [x for x in MEMORY if x >= y])
    I.figure(rf"keys and (?P<f>.{{1,40}}?) from {SIZE} on", f'read-cold from {y:,} keys, both kinds of keys', rng(lo, hi), lambda s: agrees(s, (lo, hi)), [cold],
             f'by the suite\'s word it is behind from {size(since(cold, lost))}')

    def ahead(s):
        top = size_in(s) or M
        by, cells = until(warm, lambda c: c.med > 1), [(g, i, c) for g in warm for i, c in g.cells([x for x in MEMORY if x <= top])]
        bad = [f'{g.q[-2:]} {KEYS[k]} {z:,}: {fmt(c)}' for g, (k, _, z), c in cells if c.med <= 1.005]
        level = [f'{g.q[-2:]} {KEYS[k]} {z:,}' for g, (k, _, z), c in cells if c.word == '=']
        if not cells:
            return 'missing', None
        return (f'by the suite\'s word ahead at every size to {size(until(warm, won))}' + (f', and level, not ahead, at {", ".join(level)}' if level else '')
                + f'. By the medians {rng(*span(warm, [x for x in MEMORY if x <= top]))} to {top:,} keys, above 1 at every size to {size(by)}' + (f'; not above 1 at {"; ".join(bad)}' if bad else ''),
                all(won(c) for _, _, c in cells))
    I.figure(rf"Supdb is (?P<f>ahead to {SIZE}) and at", f'the reads of the read pass, {held} over faster on one, two and three threads: to what size they lead', ahead, grids=warm,
             note='README.md has the same reads "level" from about a million keys')
    lo2, hi2 = span(warm, [3 * M])
    I.figure(r"and at (?P<f>.{1,40}?) at three million", 'the same at three million keys', rng(lo2, hi2), lambda s: agrees(s, (lo2, hi2)), warm)
    none = 'no row can hold it and the sentence names no command or commit'
    I.figure(r"(?P<f>About a tenth) of a mapped file's pages", 'the pages of a mapped file with an entry of their own', none, None)
    I.figure(r"the pass gains (?P<f>about four in a hundred)", 'what every file on pages of 2 MiB is worth to the pass', none, None)
    I.figure(r"one look in place of the search, cost (?P<f>.{1,20}?%)", 'what the table of 1,024 slots cost',
             'not of a row: the message of `957ef50be` has it (`bench/scripts/duet.sh`, `perf`, at `a25ae09fb` against `15b5e3a39`), the sentence names no command', None)
    I.figure(r"earns back after (?P<f>some eight reads a key)", 'when a fold of the pieces pays for itself', none, None)
    I.done(r"(?P<f>Done when the pass reads level at every size)", "the item's end", [cold])
    return I


ITEMS = [slowest_commits, reader_under_a_bound, an_open, the_wait, mixes, forms_stood_down, cold_reads]


def main(argv):
    if not argv or argv[0].startswith('-'):
        sys.exit(__doc__)
    short, limited = argv[0], (argv[1] if len(argv) > 1 else argv[0]).split(',')
    S = Source(short, limited)
    print(f'The figures of seven items of ROADMAP.md, from the rows in memory at {short} and under a limit at {", ".join(limited)}.\n{LEGEND}\n\nThe rows:')
    for p, r in S.rows():
        sizes = sorted({m['size'] for m in r['measurements'] if m.get('size')})
        print(f'  {os.path.relpath(p, RUNS):<44}{KEYS["i" if r.get("keys") == "Ids" else "n"]:<9}{LIMIT.get(r["machine"].get("mem_limit_bytes") or 0, "another limit"):<11}'
              f'{"-".join(f"{z:,}" for z in (sizes[:1] + sizes[-1:] if len(sizes) > 1 else sizes)):<18}{len({m["arm"] for m in r["measurements"]}):>3} arms  '
              f'{r.get("asked", {}).get("reps", "?"):>2} rounds  {r["machine"].get("cpu_model")}, '
              f'{"nobarrier: a sync flushes nothing" if "nobarrier" in r["machine"].get("filesystem", "") else "a sync flushes the device"}')
    if not S.rows():
        print('  NONE')
    count = {}
    for make in ITEMS:
        try:
            make(S).print(count)
        except Exception:  # one item that cannot be made ends none of the others
            print(f'\n!!!!! {make.__doc__}: could not be made\n{traceback.format_exc()}')
            count.setdefault('items that could not be made', []).append((make.__doc__, {'said': '', 'gives': '', 'n': 0}))
    print('\n' + '=' * 150 + '\nIn short')
    for what, figs in count.items():
        print(f'\n{len(figs)} {what}')
        if not what.startswith(('as the text has it', 'stands on its own')):
            for title, f in figs:
                said = f'"{f["said"]}"' if f['said'] else f.get('what', 'the item')
                where = f', line {f["line"]}' if f.get('line') else ''
                print(textwrap.fill(f'  {title} [{f["n"]}]{where}: {said}; the rows: {f["gives"]}', 150, subsequent_indent='      ', break_long_words=False, break_on_hyphens=False))


if __name__ == '__main__':
    main(sys.argv[1:])
