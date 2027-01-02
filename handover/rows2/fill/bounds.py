#!/usr/bin/env python3
"""bounds.py SHORT [LIMITED] [--abs] [--short] [--doc FILE]: the figures of ten items of ROADMAP.md, "Cells a comparator wins", beside what the
rows give.

SHORT    the commit of the rows in memory (bench/runs/full), and of those under a memory limit where LIMITED is not given.
LIMITED  the commit of the rows under a limit (bench/runs/ooc). Several go with commas, the first that holds a cell is read: of the
         rows of 2 January 2027 6bee8d8,31ad7f1 give the text its own figures, and 2a8b72d,6bee8d8,31ad7f1,5488cd3 are the newest row of
         each size, keys and limit (the last for ten million ids under 1 GiB). A shape that no commit named here has is said at the top,
         with the newest committed row that has it.
--abs    each arm's own medians beside every ratio.       --short  the list at the end alone.
--doc    another file in the place of /home/user/supdb/ROADMAP.md, a draft of it say.

Under each sentence, as the document has it at this moment, every figure of it stands in <<...>>, and then: what the text says, what these rows
give in the text's own way of saying it, and the cells behind it, numbers / ids, a star at the cells the sentence speaks of. A cell is

    median over median (lowest round-highest round) mean of the rounds, and the suite's word for it

The mean is the geometric one, which `cargo supdev cells` prints first, and the word is that command's rule (bench/src/cells.rs, `standing`), always
for Supdb's arm, for the first where both are its: won or lost is a mean more than 5% ahead or behind and no round more than 5% the other way, mixed
win and mixed loss the same with such a round, level the rest. In a list of cells the ratio is the mean, over the same arm as in the table.
"""
import difflib
import glob
import json
import math
import os
import re
import signal
import statistics as st
import sys
import textwrap

signal.signal(signal.SIGPIPE, signal.SIG_DFL)  # a reader that has seen enough ends it quietly
sys.path.insert(0, '/tmp/claude-0/s/040353616836/scratchpad/fill')
from rows import BENCH, RATE, Rows

ROOT = '/home/user/supdb/'
K, M, G, H = 1000, 1000 * 1000, 2**30, 5 * 2**28
IN_MEMORY = [10 * K, 30 * K, 100 * K, 300 * K, M, 3 * M]
LIMITED = [3 * M, 10 * M]
ALL = 0, G, H
UNDER = {0: 'in memory', G: '1 GiB', H: '1.25 GiB'}
KEYS = {'n': 'numbers', 'i': 'ids'}
SMALL = 'rocksdb-tuned-smallbuffers'
AHEAD, NO_ROUND_UNDER = 1.05, 0.95  # bench/src/cells.rs
# What rows of before December 29 call the cells of today. The last is another cell: its updates were drawn with repeats (bench/DESIGN.md).
OLDER = {
    ('mix100-E', 'ops_per_s'): ('ycsb-E', 'ops_per_s'),
    ('mix100s-E', 'ops_per_s'): ('ycsbs-E', 'ops_per_s'),
    ('read', 'reads_per_s_1t'): ('read', 'reads_per_s'),
    ('read-latency', 'p99_us'): ('read', 'p99_us'),
    ('multi', 'reads_per_s_1t'): ('multi', 'reads_per_s'),
    ('multi-latency', 'p99_us'): ('multi', 'p99_us'),
    ('scan-lag', 'entries_per_s_upd100pct'): ('scan-lag', 'entries_per_s_lag100pct'),
}

args, DOC = sys.argv[1:], ROOT + 'ROADMAP.md'
if '--doc' in args:
    i = args.index('--doc')
    DOC = args[i + 1]
    del args[i:i + 2]
argv = [a for a in args if not a.startswith('--')]
if not argv or '--help' in args:
    sys.exit(__doc__)
NAME = DOC.split('/')[-1]
SHORT = argv[0][:7]
LIMITS = [c[:7] for c in (argv[1] if len(argv) > 1 else SHORT).split(',') if c]
ABS, quiet = '--abs' in args, '--short' in args
NONE = '-' * 7  # no row is of this commit: the library reads SHORT's own limited rows where it is given none
mem = Rows(SHORT, NONE)
lim = [Rows(NONE, c) for c in LIMITS]


def out(s=''):
    if not quiet:
        print(s)


def wrapped(head, s, then=None):
    out(textwrap.fill(s, 150, initial_indent=head, subsequent_indent=then or ' ' * len(head), break_long_words=False, break_on_hyphens=False))


# ---- the cells


def geo(v):
    return math.exp(sum(map(math.log, v)) / len(v))


def lmdb(b):
    return 'lmdb-nordahead' if b else 'lmdb'


class Cell:
    """`a` over `c` at one size, keys and limit, never turned round; `word` is the suite's verdict, for Supdb's arm of the two."""

    def __init__(self, a, c, q, x, y, path, older):
        self.path, self.older = path, older
        self.x, self.y = ([u for u in s if u is not None] for s in (x, y))
        self.med = st.median(self.x) / st.median(self.y) if self.x and self.y and st.median(self.y) else None
        # A rep left out of a row is not named in the samples, so arms of different counts have no rounds.
        whole = len(x) == len(y) == len(self.x) == len(self.y) and all(self.x) and all(self.y)
        self.rounds = [u / v for u, v in zip(x, y)] if whole else []
        self.mean = geo(self.rounds) if self.rounds else None
        # Above one where Supdb is the better, whichever arm is over the other and whichever way the quantity is good.
        turn = a.startswith('supdb') != (not RATE(q))
        self.ours = [r if turn else 1 / r for r in self.rounds]
        if self.ours:
            m = geo(self.ours)
            self.worst = self.rounds[self.ours.index(min(self.ours))]
            self.word = 'level'
            if m > AHEAD:
                self.word = 'won' if min(self.ours) >= NO_ROUND_UNDER else 'mixed win'
            elif 1 / m > AHEAD:
                self.word = 'lost' if max(self.ours) <= 1 / NO_ROUND_UNDER else 'mixed loss'
            self.behind = self.word in ('lost', 'mixed loss')
        else:
            self.word = 'no rounds'
            self.behind = bool(self.med) and (self.med if turn else 1 / self.med) * AHEAD < 1

    def __str__(self):
        if self.med is None:
            return 'no median'
        s = '%.2f' % self.med
        s += ' (%.2f-%.2f) mean %.2f, %s' % (min(self.rounds), max(self.rounds), self.mean, self.word) if self.rounds else ' (no rounds: %d and %d samples)' % (len(self.x), len(self.y))
        if ABS:
            s += ' [%.4g v %.4g]' % (st.median(self.x), st.median(self.y))
        return s + ('~' if self.older else '')

    def short(self):
        return '%.2f, %s' % (self.mean or self.med or math.nan, self.word) + (', of the older cell' if self.older == 'another' else '')

    def each(self):
        return '; its rounds ' + ', '.join('%.2f' % r for r in self.rounds) if self.rounds else ''


def cell(a, c, w, q, z, k='n', b=0):
    """The cell from the newest file that holds both arms, of the first commit that has one; None where no row does."""
    for R in lim if b else [mem]:
        for (ww, qq), older in (((w, q), ''), (OLDER.get((w, q), (w, q)), 'another' if 'upd100' in q else 'name')):
            x, y = (R.d.get((k, b, z, arm, ww, qq)) or {} for arm in (a, c))
            for p in sorted(set(x) & set(y), reverse=True):
                return Cell(a, c, q, x[p], y[p], p, older)
    return None


def each_row(a, c, w, q, z, k='n', b=0):
    """The cell in every row loaded that holds both arms, the newest first."""
    out = {}
    for R in lim if b else [mem]:
        for (ww, qq), older in (((w, q), ''), (OLDER.get((w, q), (w, q)), 'another' if 'upd100' in q else 'name')):
            x, y = (R.d.get((k, b, z, arm, ww, qq)) or {} for arm in (a, c))
            for p in set(x) & set(y):
                out.setdefault(p, Cell(a, c, q, x[p], y[p], p, older))
    return [out[p] for p in sorted(out, key=os.path.basename, reverse=True)]


def commit(c):
    return c.path[-12:-5] if c else '-'


WIDE = 72 if ABS else 47


def table(a, c, w, q, named=(), bounds=(0,)):
    """Every size under each of the bounds, numbers / ids; `c` is an arm, or what gives one for a bound. Returns {(bound, size, keys): cell}."""
    got = {}
    arm = (lambda b: c) if isinstance(c, str) else c
    out(f'      {w}:{q}, {a} over {" / ".join(dict.fromkeys(arm(b) for b in bounds))}, numbers / ids')
    for b in bounds:
        for z in LIMITED if b else IN_MEMORY:
            line = []
            for k in 'ni':
                x = got[b, z, k] = cell(a, arm(b), w, q, z, k, b)
                line.append(('*' if (b, z, k) in named else ' ') + (str(x) if x else 'missing'))
            of = '/'.join(commit(got[b, z, k]) for k in 'ni') if b else ''
            out(f'        {UNDER[b]:<9}{z:>11,}  {line[0]:<{WIDE}} / {line[1]:<{WIDE}} {of}'.rstrip())
    if any(x and x.older for x in got.values()):
        ww, qq = OLDER[w, q]
        out(f'        ~ read as {ww}:{qq}, its name in rows of before December 29' + (': ANOTHER cell, whose updates were drawn with repeats' if 'lag100' in qq else ''))
    return got


def every(a, c, w, q, bounds=ALL):
    """A table's cells, with nothing printed."""
    arm = (lambda b: c) if isinstance(c, str) else c
    return {(b, z, k): cell(a, arm(b), w, q, z, k, b) for b in bounds for z in (LIMITED if b else IN_MEMORY) for k in 'ni'}


def where(key):
    b, z, k = key
    return f'{z:,} {KEYS[k]}' + (f' under {UNDER[b]}' if b else '')


def these(got, keys):
    return [f'{where(k)} ({got[k].short()})' for k in keys]


def led(got, but=()):
    """The cells of a table Supdb is behind in by the suite's rule."""
    return these(got, [k for k, c in got.items() if c and c.behind and k not in but])


def listed(v, none='none'):
    return ', '.join(v) if v else none


OTHERS = {}  # the durable arms of other engines, by the place of a cell
for R in lim + [mem]:
    for p, r in R.rows:
        for m in r['measurements']:
            if m.get('guarantee') == 'durable' and m.get('size') and not m['arm'].startswith(('supdb', 'floor')):
                OTHERS.setdefault((r['machine'].get('mem_limit_bytes') or 0, m['size'], 'i' if r.get('keys') == 'Ids' else 'n'), set()).add(m['arm'])


def rivals(pairs, but, bounds=ALL):
    """Where a comparator the item does not name leads, by the suite's rule: [(arm, quantity, [cells])]."""
    found = {}
    for w, q in pairs:
        for b in bounds:
            for z in LIMITED if b else IN_MEMORY:
                for k in 'ni':
                    for arm in sorted(OTHERS.get((b, z, k), set()) - set(but)):
                        c = cell('supdb', arm, w, q, z, k, b)
                        if c and c.behind:
                            found.setdefault((arm, f'{w}:{q}'), []).append(f'{where((b, z, k))} ({c.short()})')
    return [(arm, q, l) for (arm, q), l in found.items()]


# ---- what the rows give, in the text's own way

N = r'\d+(?:\.\d+)?'  # a figure, without the stop after it


def places(text):
    """The decimals the text gives a figure with."""
    return max([len(n.split('.')[1]) if '.' in n else 0 for n in re.findall(N, text or '')] or [2])


def one(v, nd):
    return 'missing' if v is None else '%.*f' % (nd, v)


def span(vals, nd):
    """'1.5 to 1.8', or one figure where both ends round to it."""
    vals = [v for v in vals if v is not None]
    if not vals:
        return 'missing'
    lo, hi = one(min(vals), nd), one(max(vals), nd)
    return lo if lo == hi else f'{lo} to {hi}'


def numbers(s):
    return [float(n) for n in re.findall(N, s.replace(',', ''))]


MARK = {
    'same': 'the same',
    'differs': '<-- DIFFERS',
    'holds': 'holds',
    'no': '<-- DOES NOT HOLD',
    'more': '<-- TRUE OF THE CELLS IT NAMES, AND OF MORE',
    'part': '<-- holds in the rows there are, AND SOME ARE MISSING',
    'two': '<-- THE SAME BY THE MEAN OF THE ROUNDS, WHERE THE OTHERS OF ITS SENTENCE ARE THE MEDIANS',
    'look': '<-- LOOK',
    'own': 'stands on its own',
    'missing': '<-- MISSING',
    'lost': '<-- NOT FOUND IN THE TEXT',
}
summary = []


def plain(pattern):
    """A pattern's own words, with dots for its figures."""
    s, depth, i = '', 0, 0
    while i < len(pattern):
        if pattern[i] == '\\':
            s, i = s + (pattern[i + 1] if not depth else ''), i + 2
            continue
        if pattern[i] == '[':
            i = pattern.index(']', i) + 1  # a class, and the + or * after it
        elif pattern.startswith('.*?', i):
            s, i = s + '...', i + 2
        elif pattern[i] in '()':
            s += '...' if not depth and pattern[i] == '(' else ''
            depth += 1 if pattern[i] == '(' else -1
        elif not depth:
            s += pattern[i]
        i += 1
    return s


class Say:
    """Prints a figure's lines and keeps them for the list at the end."""

    n = 0

    def __init__(self, item):
        self.item, self.sought = item, ''

    def put(self, text, gives, state, how='', more=()):
        Say.n += 1
        if text is None:
            text, state = f'not there: "{self.sought}"', 'lost'
        summary.append((self.item, f'({Say.n})', text, gives + ('; and at ' + listed(more) if more else ''), MARK[state]))
        out(f'\n  ({Say.n}) <<{text}>>\n      the text says  : {text}')
        wrapped('      these rows give: ', f'{gives}   {MARK[state]}')
        if more:
            wrapped('      and at more    : ', listed(more))
        if how:
            wrapped('      read as        : ', how)

    def figure(self, text, gives, how='', lack=()):
        """A figure: the same where the numbers in both are, to the text's decimals."""
        state = 'missing' if 'missing' in gives else 'same' if text and numbers(text) == numbers(gives) else 'differs'
        self.put(text, gives + (f' (NO ROW: {listed(lack)})' if lack else ''), state, how)

    def claim(self, text, gives, holds, how='', more=(), lack=()):
        """Words the rows bear out or not; `holds` is None where only a reader can tell, and `more` the cells they are as true of and do not name."""
        state = 'missing' if 'missing' in gives else 'look' if holds is None else 'no' if not holds else 'more' if more else 'part' if lack else 'holds'
        self.put(text, gives + (f' (NO ROW: {listed(lack)})' if lack else ''), state, how, more)

    def leads(self, text, who, got, named, how=''):
        """Words that say where a comparator leads: whether it does in every cell they name, and where else."""
        have = [k for k in named if got.get(k)]
        not_ = [k for k in have if not got[k].behind]
        gives = 'missing' if not have else f'{who} DOES NOT LEAD at ' + listed(these(got, not_)) if not_ else f"{who} leads in each cell named, by the suite's rule"
        self.claim(text, gives, not not_, how, led(got, named), [where(k) for k in named if k not in have] if have else ())

    def ahead(self, text, got, named, how='', older=()):
        """Words that say Supdb is ahead in every round of the cells they name; `older`, [(place, cell)], is the same cells in the other rows the words cover."""
        have = [(k, got[k], '') for k in named if got.get(k) and got[k].ours]
        lack = [where(k) for k in named if k not in [x[0] for x in have]] if have else ()
        have += [(k, c, f' in the row of {commit(c)} before it') for k, c in older if c.ours]
        bad = [x for x in have if min(x[1].ours) <= 1]
        if have and not bad:
            k, c, row = min(have, key=lambda x: min(x[1].ours))
            gives = f'ahead in every round of {len(have)} cells, the nearest {c.worst:.2f} at {where(k)}{row}'
        else:
            gives = 'BEHIND IN A ROUND at ' + listed([f'{where(k)}{row} (that round {c.worst:.2f}{c.each()}; the mean {c.short()})' for k, c, row in bad]) + f', of {len(have)} cells' if have else 'missing'
        self.claim(text, gives, not bad, how, (), lack)

    def own(self, text, why):
        self.put(text, why, 'own')

    def besides(self, what, cells):
        """What the rows show and the item does not say."""
        if cells:
            out()
            wrapped('  NOT IN THE ITEM: ', f'{what}: {listed(cells)}')
            summary.append((self.item, '   ', 'not in the item: ' + what, listed(cells), MARK['look']))

    def rivals(self, *a):
        for arm, q, cells in rivals(*a):
            self.besides(f'{arm} leads {q}', cells)


MEDIANS = 'the medians, one over the other'
MEANS = 'the mean of the rounds (geometric), which `cargo supdev cells` prints first and the text\'s "on average" means'


def val(c, how):
    return None if c is None else c.med if how is MEDIANS else c.mean


def both_ways(cells, nd, how):
    """How a figure was read, and what it is read the other way."""
    other, name = (MEANS, 'the mean of the rounds') if how is MEDIANS else (MEDIANS, 'the medians')
    return f'{how}; by {name} it is {span([val(c, other) for c in cells], nd)}'


def lacking(keys, cells):
    return [where(k) for k, c in zip(keys, cells) if not c]


# ---- the document


def the_items():
    """Every item of the list: its title, its body on one line, and the line of the file each character of the body is from."""
    found, cur = [], None
    for i, line in enumerate(open(DOC).read().split('\n'), 1):
        if line.startswith('- '):
            cur = [(i, line[2:].strip())]
            found.append(cur)
        elif cur is not None and line.startswith('  ') and line.strip():
            cur.append((i, line.strip()))
        else:
            cur = None
    for it in found:
        text, at = '', []
        for i, l in it:
            if text:
                text, at = text + ' ', at + [i]
            text, at = text + l, at + [i] * len(l)
        m = re.match(r'\*\*(.+?)\*\*\s*', text)
        if m:
            yield m[1].rstrip('.'), text[m.end():], at[m.end():], it[0][0]


DOCUMENT = {t: (b, at, line) for t, b, at, line in the_items()}


class Item:
    def __init__(self, title):
        self.title, self.say, self.figs, self.when, self.extras = title, Say(title), [], None, []
        now = title if title in DOCUMENT else next(iter(difflib.get_close_matches(title, DOCUMENT, 1, .6)), None)
        out('\n\n' + '=' * 170)
        if now is None:
            self.body, self.at, self.line = '', [], None
            out(f'## {title} [{NAME}: NOT FOUND]\n\n!!!! NOT FOUND: {DOC} has no item of this title, nor one like it. What the rows give is printed all the same.')
            summary.append((title, '   ', f'the item is not in {NAME}', 'its figures as these rows have them', MARK['lost']))
            return
        self.body, self.at, self.line = DOCUMENT[now]
        out(f'## {now} [{NAME}:{self.line}]')
        if now != title:
            out(f'\n!!!! THE TITLE HAS CHANGED: it was "{title}".')
            summary.append((title, '   ', 'the title', now, MARK['differs']))

    def fig(self, pattern, show):
        """A figure of the item, or several of one clause: the groups of the pattern are the figures, and `show(say, *groups)` prints them."""
        self.figs.append((re.search(pattern, self.body), pattern, show))

    def done(self, show):
        """What the rows say to the item's own "Done when"."""
        self.when = show

    def also(self, show):
        """What the rows show that the item does not say, printed after it."""
        self.extras.append(show)

    def end(self):
        marks = [(a, b) for m, _, _ in self.figs if m for a, b in m.regs[1:] if a >= 0]
        cuts = [0] + [m.end() for m in re.finditer(r'(?<=[.!?])\s+(?=[A-Z`(\[])', self.body)] + [len(self.body)]
        for a, b in zip(cuts, cuts[1:]):
            if a == b:
                continue
            s, here = self.body[a:b].rstrip(), sorted(x for x in marks if a <= x[0] < b)
            for x, y in reversed(here):
                s = s[:x - a] + '<<' + s[x - a:y - a] + '>>' + s[y - a:]
            out(f'\n  {NAME}:{self.at[a]}')
            wrapped('  | ', s, '  | ')
            for m, _, show in sorted((f for f in self.figs if f[0] and a <= f[0].start() < b), key=lambda f: f[0].start(1)):
                show(self.say, *m.groups())
            if s.startswith('Done when') and self.when:
                self.judge()
        for m, pattern, show in self.figs:
            if not m:
                self.say.sought = plain(pattern)
                out()
                wrapped('!!!! NOT FOUND IN THE TEXT: ', f'"{self.say.sought}". The sentence has changed or is gone. What the rows give:')
                show(self.say, *[None] * re.compile(pattern).groups)
        if self.when:
            self.judge()
        for show in self.extras:
            show(self.say)
        self.unknown(marks)

    def judge(self):
        (met, why), self.when = self.when(), None
        out()
        wrapped('      done when      : ', f'{"MET by these rows" if met else "not met by these rows" if met is False else "not for these rows to say"}: {why}')
        summary.append((self.title, '   ', 'Done when ...', ('met: ' if met else 'not met: ' if met is False else 'not for these rows to say: ') + why, MARK['look'] if met else ''))

    def unknown(self, marks):
        """Numbers of the text that no figure here covers, its sizes, limits, commands and links aside."""
        s = self.body
        plain = r'`[^`]*`', r'\]\([^)]*\)', r'\b\d{1,3}(,\d{3})+\b', r'\b1(\.25)?( and 1(\.25)?)? GiB', r'\b(1073741824|1342177280)\b', r'scans of 100 records'
        known = marks + [m.span() for p in plain for m in re.finditer(p, s)]
        spans = []
        for m in re.finditer(r'(?<![\w.])' + N, s):
            if any(a <= m.start() < b for a, b in known):
                continue
            if spans and m.start() - spans[-1][1] < 25:
                spans[-1][1] = m.end()
            else:
                spans.append([m.start(), m.end()])
        left = [' '.join(s[:a].split(' ')[-7:]) + s[a:b] + ' '.join(s[b:].split(' ')[:4]) for a, b in spans]
        if left:
            out()
            wrapped('!!!! NUMBERS IN THE TEXT THAT THIS SCRIPT KNOWS NOTHING OF: ', ' | '.join(left))
            summary.append((self.title, '   ', 'numbers this script knows nothing of', ' | '.join(left), MARK['look']))


def sizes_in(text, fallback):
    return [int(n.replace(',', '')) for n in re.findall(r'\d[\d,]*\d', text or '')] or fallback


# ---- the rows


def flushes(r):
    """Whether a sync had the device flush its cache, by the mount the stores were on (bench/src/row.rs, `sync_flushes`)."""
    options = (r['machine'].get('filesystem') or '').partition(' ')[2].split(',')
    return 'its mount is not recorded' if options == [''] else 'NO FLUSH AT A SYNC (nobarrier)' if {'nobarrier', 'barrier=0'} & set(options) else 'syncs flush'


def heaps(r):
    """Whether RocksDB's arms had one allocator heap under a limit; `cargo supdev cells` counts no cell against one that had more (bench/ARMS.md)."""
    of = [n for m in r['measurements'] if m['arm'].startswith('rocksdb') and m['quantity'] == 'malloc_heaps' for n in m['samples']]
    return '' if not r['machine'].get('mem_limit_bytes') or not any(m['arm'].startswith('rocksdb') for m in r['measurements']) else ", RocksDB with one heap" if of and set(of) == {1.0} else ", RocksDB's heaps " + ('SEVERAL' if of else 'NOT COUNTED')


def newest_with(shapes):
    """{(limit, size, keys): file} of the newest committed row under a limit that has each of these shapes, of whatever commit."""
    found, left = {}, set(shapes)
    for p in sorted(glob.glob(BENCH + 'runs/ooc/*.json'), key=os.path.basename, reverse=True) if left else []:
        r = json.load(open(p))
        b, k = r['machine'].get('mem_limit_bytes') or 0, 'i' if r.get('keys') == 'Ids' else 'n'
        for z in {m.get('size') for m in r['measurements'] if m['arm'] == 'supdb'}:
            if (b, z, k) in left:
                left.discard((b, z, k))
                found[b, z, k] = p[len(BENCH):]
        if not left:
            break
    return found


print(f'bounds.py: the rows in memory are of {SHORT}, those under a limit of {", ".join(LIMITS)}; {DOC} as it stands')
for c, R in zip([SHORT] + LIMITS, [mem] + lim):
    if not R.rows:
        print(f'  !!!! NO ROW of {c} under bench/runs/{"full" if R is mem else "ooc"}')
    twice = {}
    for p, r in R.rows:
        ms = r['measurements']
        keys, bound = 'ids' if r.get('keys') == 'Ids' else 'numbers', r['machine'].get('mem_limit_bytes') or 0
        print('  %-44s %-8s %-9s %-24s %2d arms, %s reps, %s, %s%s' % (
            p[len(BENCH):], keys, UNDER.get(bound, bound), ' '.join('%dK' % (z // K) for z in sorted({m['size'] for m in ms if m.get('size')})),
            len({m['arm'] for m in ms}), (r.get('asked') or {}).get('reps', '?'), (r['machine'].get('cpu_model') or '?').split()[-1], flushes(r), heaps(r)))
        for z in {m['size'] for m in ms if m['arm'] == 'supdb' and m.get('size')}:
            twice.setdefault((keys, bound, z), []).append(p[len(BENCH):])
    for (keys, bound, z), ps in twice.items():
        if len(ps) > 1:
            print(f'  !!!! TWO ROWS of {z:,} {keys} {UNDER.get(bound, bound)} hold `supdb`, and the newest is read: {listed(ps)}')
shapes = [(b, z, k) for b in (G, H) for z in LIMITED for k in 'ni' if not any(a == 'supdb' and (kk, bb, zz) == (k, b, z) for R in lim for (kk, bb, zz, a, w, q) in R.d)]
have = newest_with(shapes)
for key in shapes:
    print(f'  !!!! NO ROW read here is of {where(key)}' + (f': the newest committed one is {have[key]}, which LIMITED can name too' if key in have else ', nor is any committed one'))


# ---- 1. A commit an operation beside RocksDB's small write buffers

I = Item("A commit an operation beside RocksDB's small write buffers")
YCSB1 = {x: every(SMALL, 'supdb', f'ycsb1-{x}', 'ops_per_s', (0,)) for x in 'ABCDEF'}


def mix_f(say, figure, sizes):
    named = [(0, z, k) for z in sizes_in(sizes, [10 * K, 30 * K]) for k in 'ni']
    cs, nd = [YCSB1['F'].get(k) for k in named], places(figure) if figure else 1
    say.figure(figure, span([val(c, MEDIANS) for c in cs], nd) + (' times' if any(cs) else ''), both_ways(cs, nd, MEDIANS), lacking(named, cs))
    table(SMALL, 'supdb', 'ycsb1-F', 'ops_per_s', named)
    say.leads(sizes, SMALL, YCSB1['F'], named,
              'ycsb1-F, a commit an operation. "Mix F" alone is the name of another cell in the suite (bench/DESIGN.md: mix100s-F, a hundred writes a commit)')


def mix_a(say, figure, both, numbers_alone):
    named = [(0, z, k) for z in sizes_in(both, [100 * K]) for k in 'ni'] + [(0, z, 'n') for z in sizes_in(numbers_alone, [300 * K])]
    cs, nd = [YCSB1['A'].get(k) for k in named], places(figure) if figure else 1
    meds = [val(c, MEDIANS) for c in cs if c]
    say.figure(figure, span(meds, nd) + (' times' if meds else ''), 'one figure stands for every cell named: ' + ', '.join(f'{one(val(c, MEDIANS), 2)} at {where(k)}' for k, c in zip(named, cs) if c)
               + f' by {MEDIANS}; {span([val(c, MEANS) for c in cs], 2)} by the mean of the rounds', lacking(named, cs))
    table(SMALL, 'supdb', 'ycsb1-A', 'ops_per_s', named)
    say.leads(both and f'at {both}, and at {numbers_alone} over consecutive numbers', SMALL, YCSB1['A'], named)


def met(behind, *grids):
    """Whether a "Done when" is met: False where a cell is behind, None where none is and the rows lack one it speaks of, and the words for what is there."""
    cells = [(k, c) for got in grids for k, c in got.items()]
    lack = list(dict.fromkeys(where(k) for k, c in cells if not c))
    there = len(cells) - sum(not c for _, c in cells)
    return False if behind else None if lack or not cells else True, ('no rows' if not there else 'level or ahead in every cell' + (f' there is, {there} of {len(cells)}; no row: {listed(lack)}' if lack else ''))


def done_small():
    l = {x: led(YCSB1[x]) for x in 'FA'}
    state, words = met(any(l.values()), YCSB1['F'], YCSB1['A'])
    return state, '; '.join(f'mix {x} is behind at ' + listed(v) for x, v in l.items() if v) or 'F and A ' * (words != 'no rows') + words


def small_besides(say):
    for x in 'BCDE':
        say.besides(f'{SMALL} leads ycsb1-{x}:ops_per_s', led(YCSB1[x]))
        table(SMALL, 'supdb', f'ycsb1-{x}', 'ops_per_s')
    say.rivals([(f'ycsb1-{x}', 'ops_per_s') for x in 'ABCDEF'], (SMALL,), (0,))


I.fig(rf"runs mix F at ({N}(?: to {N})? times) Supdb's rate at ([\d,]+(?: and [\d,]+)*) keys", mix_f)
I.fig(rf"mix A at ({N}(?: to {N})? times) at ([\d,]+), and at ([\d,]+) over consecutive numbers", mix_a)
I.done(done_small)
I.also(small_besides)
I.end()


# ---- 2. The durable ordered load

I = Item('The durable ordered load')
LOADS = {(w, q): every('supdb', lmdb, w, q) for w in ('load', 'load-shuffled') for q in ('ops_per_s', 'commit_p99_us')}


def ordered(say, size, lead):
    named = [(0, z, k) for z in sizes_in(size, [10 * K]) for k in 'ni']
    got = LOADS['load', 'ops_per_s']
    cs = [got.get(k) for k in named]
    by = [100 * (1 / c.mean - 1) for c in cs if c and c.mean]
    gives = f"Supdb at {' and '.join(one(c.mean, 2) for c in cs if c)} of LMDB's rate over numbers and ids, so LMDB {'ahead' if sum(by) > 0 else 'BEHIND'} by {' and '.join('%.0f' % abs(x) for x in by)} in a hundred" if by else 'missing'
    say.claim(lead, gives, 7 <= sum(by) / len(by) <= 13 if by and lead == 'about a tenth' else None, both_ways(cs, 2, MEANS), (), lacking(named, cs))
    table('supdb', lmdb, 'load', 'ops_per_s', named, ALL)
    say.leads(size, 'LMDB', got, named)


def ordered_p99(say, which, bounds, lead):
    named = [(b, 10 * M, 'n') for b in (G, H)]
    got = LOADS['load', 'commit_p99_us']
    cs = [got[k] for k in named]
    m = [c.mean for c in cs if c and c.mean]
    gives = "Supdb's p99 is " + ' and '.join(f'{c.mean:.2f} times LMDB\'s under {UNDER[b]}' for (b, _, _), c in zip(named, cs) if c and c.mean) if m else 'missing'
    say.claim(lead, gives, min(m, default=0) >= 1.5 if lead == 'more than half again' else None, both_ways(cs, 2, MEANS), (), lacking(named, cs))
    table('supdb', lmdb, 'load', 'commit_p99_us', named, ALL)
    say.leads(which and f'{which} under {bounds}', 'LMDB', got, named)


def shuffled(say, size, p99):
    for text, q in ((size, 'ops_per_s'), (p99, 'commit_p99_us')):
        got = LOADS['load-shuffled', q]
        say.ahead(text, got, list(got))
        table('supdb', lmdb, 'load-shuffled', q, list(got), ALL)


def done_load():
    l = {n: led(LOADS['load', q]) for q, n in (('ops_per_s', 'the rate'), ('commit_p99_us', 'the p99'))}
    state, words = met(any(l.values()), LOADS['load', 'ops_per_s'], LOADS['load', 'commit_p99_us'])
    return state, '; '.join(f'LMDB leads {n} at ' + listed(v) for n, v in l.items() if v) or words


I.fig(r'LMDB leads it on average at ([\d,]+(?: and [\d,]+)*) keys, by ([^,.]+)', ordered)
I.fig(r'leads the p99 of its commits at ([^,.]+?) under (both bounds|1\.25 GiB|1 GiB), by ([^.]+)\.', ordered_p99)
I.fig(r"The shuffled load leads LMDB's at (every size), (its p99 with it)", shuffled)
I.done(done_load)
I.also(lambda say: say.rivals(list(LOADS), ('lmdb', 'lmdb-nordahead')))
I.end()


# ---- 3. The first read pass past memory beside the load's builds

FOUR = 'docs/measurements.md', 'Beside LMDB and RocksDB at four times the bound'


def four_times():
    """That section's table, {(row, column): figure}, and its words on one line."""
    try:
        text = open(ROOT + FOUR[0]).read()
    except OSError:
        return {}, ''
    text = re.split(r'\n#+ ', text.partition('# ' + FOUR[1] + '\n')[2])[0]
    lines = [[c.strip() for c in l.strip().strip('|').split('|')] for l in text.split('\n') if l.startswith('|')]
    return {(l[0], h): v for l in lines[2:] for h, v in zip(lines[0][1:], l[1:])}, ' '.join(text.split())


TABLE, WORDS = four_times()


def measured(*cells):
    """What that section has today where a figure comes from it: a pairing of its own, at 4b7543413, and no row."""
    return f'{FOUR[0]}, "{FOUR[1]}", a pairing of its own at 4b7543413, has ' + ', '.join(f'{r} against {c}: {TABLE.get((r, c), "NOT FOUND THERE")}' for r, c in cells)


I = Item("The first read pass past memory beside the load's builds")
NEAR = H, 10 * M, 'i'


def threads(w, q):
    """The three cells of a pass at one, two and three threads; a scan's first has no suffix."""
    return [(w, q + ('' if t == 1 and w == 'scan' else f'_{t}t')) for t in (1, 2, 3)]


READS, SCANS, TAIL = threads('read', 'reads_per_s'), threads('scan', 'entries_per_s'), ('read-latency', 'p99_us')


def at(key, a, c, pairs):
    return [cell(a, c, w, q, key[1], key[2], key[0]) for w, q in pairs]


def own_first(say, rate, level):
    say.own(rate and rate + " of LMDB's", measured(('Point reads, 1 thread', 'LMDB')))
    say.own(level, measured(('Point reads, 1 thread', 'LMDB, `--compress 0`')))


def first_reads(say, three, cpu, same):
    cs, nd = at(NEAR, 'supdb', 'lmdb-nordahead', READS), places(three) if three else 2

    def in_turn(how):
        return '%s, %s and %s' % tuple(one(val(c, how), nd) for c in cs)

    say.figure(three, in_turn(MEANS), f'{MEANS}; by the medians it is {in_turn(MEDIANS)}')
    for w, q in READS:
        table('supdb', 'lmdb-nordahead', w, q, [NEAR], (G, H))
    c = at(NEAR, 'supdb', 'lmdb-nordahead', [('read', 'cpu_us_per_op_1t')])[0]
    say.claim(cpu, f"{one(c.mean, 2)} times LMDB's CPU a read by the mean of the rounds, {one(c.med, 2)} by the medians" if c else 'missing', abs(c.med - 3) < .25 if c and cpu == 'three times' else None)
    table('supdb', 'lmdb-nordahead', 'read', 'cpu_us_per_op_1t', [NEAR], (G, H))
    cs = at(NEAR, 'supdb-noadvice', 'supdb', READS)
    say.claim(same and '`supdb-noadvice` ' + same, in_turn(MEANS) + " of the default's rate", all(c and c.word == 'level' for c in cs), "level by the suite's rule on each count of threads")
    for w, q in READS:
        table('supdb-noadvice', 'supdb', w, q, [NEAR], (G, H))


def done_first():
    l = [f'lmdb-nordahead {w}:{q} at ' + listed(v) for w, q in READS + [TAIL] for v in [led(every('supdb', 'lmdb-nordahead', w, q, (G, H)))] if v]
    l += [f'{arm} {q} at ' + listed(v) for arm, q, v in rivals(READS + [TAIL], ('lmdb-nordahead',), (G, H))]
    have = any(c for w, q in READS for c in every('supdb', 'lmdb-nordahead', w, q, (G, H)).values())
    return (False if l else None), 'in the rows, whose stores are 0.3 to 1.1 times their limit and not four times, ' + ('a comparator leads: ' + '; '.join(l) if l else 'no comparator leads the pass') if have else 'no rows'


def first_besides(say):
    say.besides('LMDB leads the p99 of a point read (read-latency:p99_us), which "Done when" names', led(every('supdb', 'lmdb-nordahead', *TAIL, (G, H))))
    table('supdb', 'lmdb-nordahead', *TAIL, [NEAR], (G, H))


I.fig(rf"its one-thread rate is ({N}) of LMDB's, and (level) at values that do not compress", own_first)
I.fig(rf"the point reads alone run at ({N}, {N} and {N}) of LMDB's rate on one, two and three threads, the first at ([^;]+?) its CPU a read; `supdb-noadvice` (reads the same)", first_reads)
I.done(done_first)
I.also(first_besides)
I.end()


# ---- 4. One-thread scans past memory of values that do not compress

I = Item('One-thread scans past memory of values that do not compress')


def own_scans(say, rate, rounds, resolved, lead):
    col = 'RocksDB, `--compress 0`'
    say.own(rate, measured(('Scans of 100, 1 thread', col)))
    m = re.search(r'One-thread scans of values that do not compress are .*?resolved\.', WORDS)
    for g in (rounds, resolved):
        say.own(g, f'the same section has: {m[0] if m else "NOT FOUND THERE"}')
    say.own(lead, measured(('Scans of 100, 2 threads', col), ('Scans of 100, 3 threads', col)))


I.fig(rf"they read ({N}) of `rocksdb-tuned`'s, behind in (four rounds of six) and \[(not resolved)\]\([^)]*\)\. On two and three threads (they lead)", own_scans)
I.done(lambda: (None, 'no row is at four times its limit or of values that do not compress'))
I.end()


# ---- 5. Scans over random ids near the limit

I = Item('Scans over random ids near the limit')


def scans(say, range_):
    cs, nd = at(NEAR, 'supdb', 'lmdb-nordahead', SCANS), places(range_) if range_ else 2

    def in_turn(how):
        return ', '.join(one(val(c, how), nd) for c in cs)

    say.figure(range_, span([val(c, MEANS) for c in cs], nd), f'{MEANS}: {in_turn(MEANS)} on one, two and three threads; by the medians they are {in_turn(MEDIANS)}')
    for w, q in SCANS:
        table('supdb', 'lmdb-nordahead', w, q, [NEAR], (G, H))


def done_scans():
    have = [(f'{t} threads' if t > 1 else 'one thread', b, c) for b in (G, H) for t, c in zip((1, 2, 3), at((b, 10 * M, 'i'), 'supdb', 'lmdb-nordahead', SCANS)) if c and c.ours]
    bad = [f'{t} under {UNDER[b]} ({min(c.ours):.2f})' for t, b, c in have if min(c.ours) < NO_ROUND_UNDER]
    return (False if bad else None if len(have) < 6 else True), ('at ten million ids a round is under 0.95 on ' + listed(bad) if bad else 'at ten million ids level or ahead in every round' if have else 'no rows') + (
        f'; {len(have)} of its 6 cells have a row' if have and len(have) < 6 else '')


def scans_besides(say):
    for w, q in SCANS:
        say.besides(f'LMDB leads {w}:{q} elsewhere too', led(every('supdb', 'lmdb-nordahead', w, q, (G, H)), [NEAR]))
    say.rivals(SCANS, ('lmdb-nordahead',), (G, H))


I.fig(rf"scans of 100 records run at ({N}(?: to {N})?) of LMDB's rate on one to three threads", scans)
I.done(done_scans)
I.also(scans_besides)
I.end()


# ---- 6. Mix E under a bound

I = Item('Mix E under a bound')
MIX_E = ('mix100s-E', 'scrambled'), ('mix100-E', 'with adjacent hot keys')
ES = {w: every('supdb', 'lmdb-nordahead', w, 'ops_per_s', (G, H)) for w, _ in MIX_E}
E10 = [(b, 10 * M, 'n') for b in (G, H)]


def mix_e(say, b, texts):
    for text, (w, name) in zip(texts, MIX_E):
        c = ES[w][b, 10 * M, 'n']
        say.figure(text, one(val(c, MEANS), places(text) if text else 2) + ('x' if c else ''), f'{name}, {where((b, 10 * M, "n"))}: {both_ways([c], 2, MEANS)}' + (c.each() if c else ''))


def mix_e_near(say, mixed, scrambled, adjacent, near):
    cs = [ES[w][H, 10 * M, 'n'] for w, _ in MIX_E]
    say.claim(mixed, ', '.join(f'{n}: {c.word}' if c else 'missing' for c, (_, n) in zip(cs, MIX_E)), all(c and c.rounds and min(c.rounds) < 1 < max(c.rounds) for c in cs), 'rounds on both sides of one in both families')
    mix_e(say, H, (scrambled, adjacent))
    low = [min(c.rounds) if c and c.rounds else None for c in cs]
    say.claim(near and 'near ' + near, 'the lowest rounds are ' + ' and '.join(one(v, 2) for v in low), all(v is not None and abs(v - float(near)) < .03 for v in low) if near else None)
    for w, _ in MIX_E:
        table('supdb', 'lmdb-nordahead', w, 'ops_per_s', E10, (G, H))


def done_e():
    have = [(w, k) for w, _ in MIX_E for k in E10 if ES[w][k]]
    bad = [f'{w} at {where(k)} ({ES[w][k].short()})' for w, k in have if ES[w][k].word not in ('won', 'mixed win')]
    return (False if bad else True if len(have) == 4 else None), 'not ahead on average at ' + listed(bad) if bad else f'ahead on average in {len(have)} of the 4 cells of ten million numbers' if have else 'no rows'


def e_besides(say):
    for w, _ in MIX_E:
        say.besides(f'LMDB leads {w} elsewhere too', led(ES[w], E10))
    say.rivals([(w, 'ops_per_s') for w, _ in MIX_E], ('lmdb-nordahead',), (G, H))


I.fig(rf'it is (mixed) beside LMDB: ({N}x) scrambled and ({N}x) with adjacent hot keys on average, each with a round near ({N})', mix_e_near)
I.fig(rf'Under 1 GiB Supdb leads at ({N}x) and ({N}x)', lambda say, *t: mix_e(say, G, t))
I.done(done_e)
I.also(e_besides)
I.end()


# ---- 7. The pass after a full rewrite under a bound

I = Item('The pass after a full rewrite under a bound')
LAST = 'scan-lag', 'entries_per_s_upd100pct'
AFTER = every('supdb', 'lmdb-nordahead', *LAST, (G, H))


def after_rewrite(say, at1, at125, ten, reps):
    named = [(at1, (G, 3 * M, 'i')), (at125, (H, 3 * M, 'i')), (ten, (H, 10 * M, 'i'))]
    for text, key in named:
        c, nd = AFTER[key], places(text) if text else 2
        mid, mean = one(val(c, MEDIANS), nd), one(val(c, MEANS), nd)
        how = f'{where(key)}: {both_ways([c], 2, MEDIANS)}' + (c.each() if c else '')
        if text and c and numbers(text) != numbers(mid) and numbers(text) == numbers(mean):
            say.put(text, f'{mid}, and {mean} by the mean of the rounds', 'two', how)
        else:
            say.figure(text, mid, how)
    c = AFTER[G, 10 * M, 'i']
    say.own(reps, 'two single reps of the command beside it, at 6755bf0a7. A row of ten million ids under 1 GiB, which they stand in for: ' + (f'{c}, and the text can have it in their place' if c else 'none here'))
    table('supdb', 'lmdb-nordahead', *LAST, [k for _, k in named], (G, H))


def done_after():
    ids = {k: c for k, c in AFTER.items() if k[2] == 'i'}
    bad = [f'{where(k)} ({min(c.ours):.2f})' for k, c in ids.items() if c and c.ours and min(c.ours) <= 1]
    lack = [where(k) for k, c in ids.items() if not c]
    return (False if bad else None if lack else True), ('over ids a round is behind at ' + listed(bad) if bad else 'over ids no round is behind') + ('; no row: ' + listed(lack) if lack else '') if any(ids.values()) else 'no rows'


def after_besides(say):
    say.besides('LMDB leads the pass over consecutive numbers too, where the sentence speaks of ids alone', led({k: c for k, c in AFTER.items() if k[2] == 'n'}))
    say.rivals([LAST], ('lmdb-nordahead',), (G, H))


I.fig(rf"run at ({N}) and ({N}) of LMDB's rate at three million keys under 1 and 1\.25 GiB, at ({N}) at ten million under 1\.25 GiB, and at ({N} to {N}) there under 1 GiB in two single reps", after_rewrite)
I.done(done_after)
I.also(after_besides)
I.end()


# ---- 8. Keys of several values, and keys with gaps

I = Item('Keys of several values, and keys with gaps')
MULTI = ('multi', 'reads_per_s_1t'), ('multi-latency', 'p99_us')
MULTIS = {w: every('supdb', lmdb, w, q) for w, q in MULTI}
NAMED = [(0, z, k) for z in IN_MEMORY for k in 'ni'] + [(b, 3 * M, k) for b in (G, H) for k in 'ni'] + [(H, 10 * M, 'i')]


def inline_bytes():
    try:
        now = re.search(r'^\s+inline_bytes: (\d+),', open(ROOT + 'src/db/options.rs').read(), re.M)
    except OSError:
        now = None
    return f'the default of Options::inline_bytes, {now[1] if now else "NOT FOUND"} in src/db/options.rs; no row'


def at_ten(say, text):
    say.own(text, 'one sitting of single reps of the command beside it, at 6755bf0a7. The rows at ten million: ' + '; '.join(f'{where(k)} {c or "missing"}' for k, c in MULTIS['multi'].items() if k[1] == 10 * M))


def in_every_round(say, since, rate, p99):
    say.put(since, f'the rows read here are of {SHORT} in memory and of {", ".join(LIMITS)} under a limit', 'holds' if since in [SHORT] + LIMITS else 'look', 'a commit the sentence names, and has to name anew with the rows')
    # "In the rows from a commit on" is every row from that commit's first on, not the newest of each cell alone.
    first = min((os.path.basename(p) for R in [mem] + lim for p, _ in R.rows if p[-12:-5] == since), default='')
    for text, (w, q) in zip((rate, p99), MULTI):
        older = [(key, c) for key in NAMED for c in each_row('supdb', lmdb(key[0]), w, q, key[1], key[2], key[0])[1:] if os.path.basename(c.path) >= first]
        say.ahead(text, MULTIS[w], NAMED, 'the sentence names every cell but those of ten million keys that are not random ids under 1.25 GiB, in every row read here from '
                  f'{since or "its commit"} on', older)
        table('supdb', lmdb, w, q, NAMED, ALL)


def older_multi(say, of, at1, at125):
    keys = [(b, 10 * M, 'n') for b in (G, H)]
    cs = [MULTIS['multi'][k] for k in keys]
    now = list(dict.fromkeys(commit(c) for c in cs if c))
    say.put(of, 'the rows of ten million numbers read here are of ' + listed(now, 'no commit, missing'), 'missing' if not now else 'holds' if now == [of] else 'look', 'a commit the sentence names, and has to name anew with the rows')
    for text, key, c in zip((at1, at125), keys, cs):
        say.figure(text, one(val(c, MEANS), places(text) if text else 2), f'{where(key)}: {both_ways([c], 2, MEANS)}' + (c.each() if c else '') + '; it stands in the table of multi:reads_per_s_1t above')


def constants(say, width, eight):
    say.own(width and width + ' bytes', inline_bytes())
    say.own(eight, 'the shape of `multi`, eight values of 100 bytes a key; no row')


def done_multi():
    l = [f'{w} at ' + listed(v) for w, _ in MULTI for v in [led({k: c for k, c in MULTIS[w].items() if k[0]})] if v]
    have = any(c for k, c in MULTIS['multi'].items() if k[0])
    return (False if l else None), ('LMDB leads under a limit: ' + '; '.join(l) if l else 'level or ahead under both limits in every cell there is' if have else 'no rows') + '; whether the form is built no row says'


def multi_besides(say):
    older = [(b, 10 * M, 'n') for b in (G, H)]
    say.besides('LMDB leads multi:reads_per_s_1t in cells no sentence names', led(MULTIS['multi'], NAMED + older))
    say.besides('LMDB leads the p99 too (multi-latency:p99_us) where the sentence of the rows that have Supdb behind says the rate alone', led({k: MULTIS['multi-latency'][k] for k in older}))
    say.besides('LMDB leads multi-latency:p99_us in cells no sentence names', led(MULTIS['multi-latency'], NAMED + older))
    say.rivals(MULTI, ('lmdb', 'lmdb-nordahead'))


I.fig(rf'read at ({N}x to {N}x) of `lmdb-nordahead` at ten million keys under both bounds', at_ten)
I.fig(r'In the rows from `([0-9a-f]+)` on, .*?Supdb leads LMDB in (every round), (its p99 with it)', in_every_round)
I.fig(rf"Those of ten million consecutive numbers, at `([0-9a-f]+)`, are older than that sitting and have it behind, at ({N}) and ({N}) of LMDB's rate", older_multi)
I.fig(r"holds at most (\d+) bytes of values, which `multi`'s (eight of 100) do not", constants)
I.done(done_multi)
I.also(multi_besides)
I.end()


# ---- 9. A second layout for larger values

I = Item('A second layout for larger values')


def only_heldout(say, text):
    rows = [p[len(BENCH):] for p, r in mem.held if any(m['workload'] == 'heldout' for m in r['measurements'])]
    # A row names its value size where it is not the suite's hundred (bench/src/row.rs).
    other = [p[len(BENCH):] for p, r in mem.rows + [x for R in lim for x in R.rows] + mem.held if (r.get('value_size') or 100) != 100]
    say.claim(text, f'rows of {SHORT} with `heldout`: {listed(rows)}; rows read here of values of another length: {listed(other)}' if rows or other else 'missing', bool(rows) and not other)


I.fig(r'`Options::inline_bytes` together, (\d+) by default', lambda say, t: say.own(t, inline_bytes()))
I.fig(r'so at the (1 KB) records of YCSB', lambda say, t: say.own(t, "YCSB's record as it ships, ten fields of 100 bytes; no row"))
I.fig(r'(Only the held-out workload) \(`heldout`, in rows under `bench/runs/quick/`\)', only_heldout)
I.done(lambda: (None, 'it wants rows at --value-size 1024, and the release takes none (bench/scripts/final_rows.py)'))
I.end()


# ---- 10. A snapshot's hold against the comparators

I = Item("A snapshot's hold against the comparators")
HOLD = 'supdb', 'rocksdb-tuned-memtable', 'rocksdb-tuned', 'lmdb'
DISK, MEMORY = 'kept_disk_bytes_per_byte', 'kept_memory_bytes_per_byte'


def held(arm, q, z, k):
    """The samples of the reps that have the cell, and the reps its row was asked for."""
    by = mem.d.get((k, 0, z, arm, 'snapshot-hold', q)) or {}
    asked = next(((r.get('asked') or {}).get('reps') for p, r in reversed(mem.rows) if (r.get('keys') == 'Ids') == (k == 'i') and any(m['arm'] == arm and m.get('size') == z for m in r['measurements'])), None)
    return ([x for x in by[max(by)] if x is not None] if by else []), asked


def kept(arms, q, sizes):
    return [st.median(v) for a in arms for z in sizes for k in 'ni' for v in [held(a, q, z, k)[0]] if v]


def hold_table(q):
    out(f'      snapshot-hold:{q}, bytes kept a byte stored: median (lowest rep-highest rep) and the reps that have the cell, numbers / ids')
    for arm in HOLD:
        for z in IN_MEMORY:
            line = []
            for k in 'ni':
                v, asked = held(arm, q, z, k)
                line.append('%.3f (%.2f-%.2f) %d of %s reps' % (st.median(v), min(v), max(v), len(v), asked) if v else f'left out of all {asked} reps' if asked else 'missing')
            out(f'        {arm:<24}{z:>10,}  {line[0]:<34} / {line[1]}')


def hold_disk(say, ours, size, rocks, theirs):
    def figure(text, *arms):
        v = kept(arms, DISK, IN_MEMORY)
        say.figure(text, span(v, places(text) if text else 1), f'{" and ".join(arms)}: the medians over the sizes and both keys, from the lowest to the highest: {span(v, 2)}')

    figure(ours, 'supdb')
    lack = [f'{z:,} {KEYS[k]}' for z in IN_MEMORY for k in 'ni' if not held('supdb', DISK, z, k)[0]]
    say.claim(size, 'missing' if len(lack) == 2 * len(IN_MEMORY) else 'a cell at the others' if lack else 'a cell at every size', not lack, lack=lack)
    figure(rocks, 'rocksdb-tuned', 'rocksdb-tuned-memtable')
    figure(theirs, 'lmdb')
    hold_table(DISK)


def hold_memory(say, ours, to, none, mostly):
    top = sizes_in(to, [100 * K])[-1]
    small_, above = [z for z in IN_MEMORY if z <= top], [z for z in IN_MEMORY if z > top]
    v = kept(['supdb'], MEMORY, small_)
    say.figure(ours, span(v, places(ours) if ours else 1), f'supdb: the medians over the sizes to {top:,} keys and both keys, from the lowest to the highest: {span(v, 2)}')
    reps = {z: [len(held('supdb', MEMORY, z, k)[0]) for k in 'ni'] for z in IN_MEMORY}
    asked = sum(held('supdb', MEMORY, z, k)[1] or 0 for z in above for k in 'ni')
    say.claim(to and f'to {to} keys', 'the reps that have the cell, numbers / ids: ' + ', '.join(f'{z:,}: {a}/{b}' for z, (a, b) in reps.items()) if any(map(any, reps.values())) else 'missing',
              all(min(reps[z]) > 0 for z in small_) and not any(min(reps[z]) > 3 for z in above), 'so far as both keys have it in most reps')
    v = kept(HOLD[1:], MEMORY, small_)
    say.claim(none, f'{max(v):.3f} bytes a byte stored at the most' if v else 'missing', max(v, default=1) < .05)
    why = {}
    for p, r in mem.rows:
        for x in r.get('left_out') or []:
            m = re.match(rf'snapshot-hold {MEMORY} at (\d+), rep \d+: (.*)', x[1])
            if x[0] == 'supdb' and m and int(m[1]) > top:
                why[m[2]] = why.get(m[2], 0) + 1
    have = sum(sum(reps[z]) for z in above)
    say.claim(mostly, f'{have} of {asked} reps above {top:,} keys have the cell' if asked else 'missing', have < asked / 2, 'left out because ' + listed([f'"{w}" ({n} reps)' for w, n in why.items()], 'of nothing the rows say'))
    hold_table(MEMORY)


def done_hold():
    l, judged = [], 0
    for q, name in ((DISK, 'on disk'), (MEMORY, 'in memory')):
        for k in 'ni':
            bad = []
            for z in IN_MEMORY:
                v = {a: held(a, q, z, k)[0] for a in HOLD}
                best = min((st.median(x) for a, x in v.items() if a != 'supdb' and x), default=None)
                if v['supdb'] and best is not None:
                    judged += 1
                    if st.median(v['supdb']) > best + .05:
                        bad.append(f'{z:,}')
            if bad:
                l.append(f'{name} over {KEYS[k]} at ' + ('every size' if len(bad) == len(IN_MEMORY) else listed(bad)))
    return (not l if judged else None), ('more is kept than the better comparator keeps ' + '; '.join(l) if l else f'level with the better comparator in the {judged} cells there are' if judged else 'no rows') + '. Whether it is stated as a price bench/DESIGN.md says'


I.fig(rf'keeps ({N}(?: to {N})?) bytes on disk a byte stored at (every size), where RocksDB keeps ({N}(?: to {N})?) and LMDB ({N}(?: to {N})?)', hold_disk)
I.fig(rf'It keeps ({N}(?: to {N})?) anonymous bytes a byte stored to ([\d,]+) keys, where either comparator keeps (next to none); above, the full rows (mostly leave the cell out)', hold_memory)
def hold_besides(say):
    for q, name in ((DISK, 'on disk'), (MEMORY, 'in memory')):
        for arm in sorted({a for (k, b, z, a, w, qq) in mem.d if (w, qq) == ('snapshot-hold', q) and a.startswith(('rocksdb', 'lmdb', 'faster')) and a not in HOLD}):
            v, of = kept([arm], q, IN_MEMORY), kept(HOLD[1:3] if arm.startswith('rocksdb') else HOLD[3:], q, IN_MEMORY)
            if v and of and max(v) > max(of) + .05:
                say.besides(f'{arm} keeps more {name} than the arms the sentence is held to, {span(of, 2)}', [f'{span(v, 2)} bytes a byte stored'])


I.done(done_hold)
I.also(hold_besides)
I.end()


# ---- the list

print('\n\n' + '=' * 170 + '\nEVERY FIGURE, AND WHETHER THESE ROWS GIVE IT')
last = None
for item, n, text, gives, mark in summary:
    if item != last:
        print(f'\n{item}')
        last = item
    print(textwrap.shorten(f'  {n} {text}  =>  {gives}', 250, placeholder=' ...') + (f'   {mark}' if mark else ''))
print(f'\n{Say.n} figures and words: ' + '; '.join(f'{c} {m.replace("<-- ", "")}' for m in MARK.values() for c in [sum(x[4] == m and x[1].startswith("(") for x in summary)] if c))
