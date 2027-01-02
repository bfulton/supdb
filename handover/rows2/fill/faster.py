#!/usr/bin/env python3
"""faster.py SHORT [LIMITED]: the figures of ROADMAP.md's items beside FASTER, of the scattered load's commits and of the buffered
arm, computed from the rows of commit SHORT (in memory) and of LIMITED (under a memory limit; SHORT's own where it is left out).
LIMITED may be several commits with commas between them: the first that holds a cell gives it.

Each item prints its sentences as ROADMAP.md has them now, each figure in <<...>>, then under each figure the text's words, what these
rows give in the same form, and the cells behind it: every size and both kinds of keys, as median (lowest round-highest round).
A figure the document takes from a command of its own is named so, and nothing is computed for it; where rows could take the command's
place their cells stand below it.

How a cell is read. One arm's median over the other's, and the rounds' own ratios for the lowest and the highest. A table says at its
head which way it stands. The line under it is the suite's own rule (bench/DESIGN.md, "Cells"; bench/src/cells.rs, standing): an arm is
ahead where the geometric mean of the rounds' ratios is past 5%, and with a star where it is behind by more than 5% in no round. Where
the median and that mean fall on two sides of the 5% the cell is "unclear". The `words` lines hold the sentence's words against the
medians, less than 5% being level.

Nothing here ends the script: a cell no row holds is printed as missing, and a sentence that is not found is said so in capitals."""
import bisect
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
from rows import BENCH, RATE, Rows  # noqa: E402

DOC = os.path.join(os.path.dirname(BENCH.rstrip('/')), 'ROADMAP.md')
LADDER = (10_000, 30_000, 100_000, 300_000, 1_000_000, 3_000_000)
GIB = 2 ** 30
BOUNDS = (GIB, 5 * 2 ** 28)
KEYS = {'n': 'numbers', 'i': 'ids'}
AHEAD = 1.05  # cells.rs, AHEAD
NO_ROUND_UNDER = 0.95  # cells.rs, NO_ROUND_UNDER
NEEDED = {'p99_us': 100, 'commit_p99_us': 100, 'p999_us': 1000, 'commit_p999_us': 1000}  # figures.rs, samples_needed
OFFERED = {'beside-10k': 10_000, 'beside-30k': 30_000, 'beside-100k': 100_000}  # run.rs, BESIDE_RATES
SWEEP = 'scan-lag'

# Supdb's arm beside FASTER: today's, the one of the rows in memory at 6bee8d8, and the one of the bounded rows before them.
OURS = ('supdb-heldpartinplace', 'supdb-heldinplace', 'supdb-heldpart')
FASTER = 'faster'
NOSYNC, DURABLE = 'supdb-nosync', 'supdb'
LMDB = 'lmdb-nosync-writemap'
TUNED, SMALL, MEMTABLE = 'rocksdb-tuned-nosync', 'rocksdb-tuned-nosync-smallbuffers', 'rocksdb-tuned-nosync-memtable'
ARMS = OURS + (FASTER, NOSYNC, DURABLE, LMDB, TUNED, SMALL, MEMTABLE, 'rocksdb-tuned', 'rocksdb-plain')
READ_UNDER = (SWEEP, 'lag-burst', 'read-absent')  # the workloads the figures are of, under a limit and in memory
READ = ('load ', 'load-shuffled ', 'beside-') + READ_UNDER
WIDTH = 118


def short(size):
    return '%dM' % (size // 10 ** 6) if size >= 10 ** 6 else '%dK' % (size // 1000)


def gib(bound):
    return 'under %g GiB' % (bound / GIB) if bound else 'in memory'


def name(key):
    size, k, bound = key
    return '%s %s%s' % (short(size), KEYS[k], ' ' + gib(bound) if bound else '')


def num(v):
    return '%.3f' % v if v < 0.0995 else '%.2f' % v if v < 9.995 else '%.1f' % v


# The rows.


def names_of(q):
    """A quantity's name, and the one older rows have it under."""
    yield q
    if '_upd' in q:
        yield q.replace('_upd', '_lag')
    if q.endswith('_1t'):
        yield q[:-3]


class All:
    """The rows in memory of one commit and the bounded ones of one commit or several."""

    def __init__(self, full, limited):
        first, *rest = [s for s in (limited or full).split(',') if s]
        self.sets = [Rows(full, first)] + [Rows('-' * 7, s) for s in rest]

    def rows(self):
        return [t for s in self.sets for t in s.rows]

    def both(self, a, c, w, q, size, k, bound):
        """The rounds of two arms of one file, and the file: where two files of a commit hold both, the newest, as the document's opening has it."""
        for s in self.sets:
            for named in names_of(q):
                x, y = (s.d.get((k, bound, size, arm, w, named)) or {} for arm in (a, c))
                p = max(set(x) & set(y), key=os.path.basename, default=None)
                if p:
                    return x[p], y[p], p
        return None

    def one(self, arm, w, q, size, k, bound=0, file=None):
        for s in self.sets:
            for named in names_of(q):
                by = s.d.get((k, bound, size, arm, w, named))
                if by and (file is None or file in by):
                    return by[file or max(by, key=os.path.basename)]
        return None

    def sizes(self, arm, bound=0):
        return sorted({z for s in self.sets for k in KEYS for z in s.sizes(arm, k, bound)})

    def arms(self, bound=0):
        return sorted({a for s in self.sets for k in KEYS for a in s.arms(k, bound)})

    def ours(self, bound=0):
        """Supdb's arm beside FASTER in these rows, or None."""
        have = self.arms(bound)
        return next((a for a in OURS if a in have), None)


ROWS = None  # the one All, made in main


class Cell:
    """One quantity of one workload at one size, keys and bound: Supdb's arm beside another's, both of one file.
    `lead` is how many times the other is the better: its rate over Supdb's, or Supdb's latency over its."""

    def __init__(self, arm, other, w, q, key, x, y, path):
        size, k, bound = key
        self.arm, self.path, self.key = arm, path, key
        turned = (lambda u, v: v / u) if RATE(q) else (lambda u, v: u / v)
        self.ours, self.theirs = [u for u in x if u], [v for v in y if v]
        rounds = [turned(u, v) for u, v in zip(x, y) if u and v]
        self.lead = turned(st.median(self.ours), st.median(self.theirs))
        self.paired, self.n = len(x) == len(y), len(rounds)
        self.lo, self.hi = min(rounds), max(rounds)
        self.mean = math.exp(st.mean(math.log(r) for r in rounds))
        self.few = None
        need = NEEDED.get(q)
        if need:
            count = 'commits' if q.startswith('commit_') else 'reads' if w.startswith('beside') else 'ops'
            counts = [v for s in (arm, other) for v in ROWS.one(s, w, count, size, k, bound, path) or [] if v is not None]
            if counts and min(counts) < need:
                self.few = (int(min(counts)), count, need)

    def side(self):
        """1 the other ahead, -1 Supdb, 0 level, None where the median and the rounds' mean do not agree."""
        by = [1 if v > AHEAD else -1 if v < 1 / AHEAD else 0 for v in (self.lead, self.mean)]
        return by[0] if by[0] == by[1] else None

    def every(self):
        """Whether the arm that is ahead is behind by more than 5% in no round."""
        return self.paired and (self.lo >= NO_ROUND_UNDER if self.lead > 1 else 1 / self.hi >= NO_ROUND_UNDER)

    def by(self, view, what='lead'):
        v = getattr(self, what)
        return v if view == 'lead' else 1 / v

    def text(self, view):
        if not self.paired:
            return '%s (uneven)' % num(self.by(view))
        lo, hi = sorted((self.by(view, 'lo'), self.by(view, 'hi')))
        return '%s (%s-%s)' % (num(self.by(view)), num(lo), num(hi))


def cell(arms, other, w, q, size, k, bound=0):
    """The cell of the first of `arms` the rows hold beside the other, or None."""
    for arm in (arms,) if isinstance(arms, str) else arms:
        t = ROWS.both(arm, other, w, q, size, k, bound)
        if t and any(u and v for u, v in zip(t[0], t[1])):
            return Cell(arm, other, w, q, (size, k, bound), *t)
    return None


class Table(dict):
    """{(size, keys, bound): Cell or None}, and which way it is printed: `lead`, how many times the other is ahead, or `share`, Supdb's
    part of the other's rate (of a latency, the other's over Supdb's)."""
    view = 'lead'

    def some(self, sizes=None, keys='ni'):
        return [c for (z, k, _), c in self.items() if c and (sizes is None or z in sizes) and k in keys]

    def at(self, size, bound=0):
        """Both kinds of keys at one size."""
        cells = [self.get((size, k, bound)) for k in KEYS]
        return ' / '.join(num(c.by(self.view)) if c else 'missing' for c in cells)

    def span(self, sizes=None, keys='ni', form=num):
        return span([c.by(self.view) for c in self.some(sizes, keys)], form)

    def top(self, sizes=None):
        """The furthest the other leads, and where."""
        cells = self.some(sizes)
        if not cells:
            return 'missing'
        c = max(cells, key=lambda c: c.lead)
        return '%s times (%s)' % (num(c.lead), name(c.key))

    def ask(self, test, sizes, keys, bounds):
        return [('%s (%s)' % (name((z, k, b)), num(c.by(self.view))) if c else name((z, k, b)), test(c) if c else None)
                for b in bounds for k in keys for z in sizes for c in [self.get((z, k, b))]]

    # For `words`: each cell's name, and True, False or None where it is missing. By the medians, under 5% being level.
    def leads(self, sizes, keys='ni', bounds=(0,)):
        return self.ask(lambda c: c.lead > AHEAD, sizes, keys, bounds)

    def not_behind(self, sizes, keys='ni', bounds=(0,)):
        return self.ask(lambda c: c.lead <= AHEAD, sizes, keys, bounds)

    def ours_ahead(self, sizes, keys='ni', bounds=(0,)):
        return self.ask(lambda c: c.lead < 1 / AHEAD, sizes, keys, bounds)


def holding(tests):
    """The cells of [(name, True, False or None where it is missing)] that hold, those missing told apart from those that do not."""
    yes, gone = [n for n, t in tests if t], [n for n, t in tests if t is None]
    if len(gone) == len(tests):
        return 'MISSING, every cell'
    return (', '.join(yes) or 'no cell') + (' (MISSING: %s)' % ', '.join(gone) if gone else '')


_BOUNDED = []  # (file, keys, bound, its cells) of every committed row under a limit, the newest first; read once, and only for a missing cell


def newest_with(arms, other, w, q, key):
    """The newest committed row of any commit that holds a cell under a limit these rows do not: (its file, the arm), or None."""
    if not _BOUNDED:
        for p in sorted(glob.glob(BENCH + 'runs/ooc/*.json'), reverse=True):  # a file's name begins with its hour
            with open(p, encoding='utf-8') as f:
                r = json.load(f)
            _BOUNDED.append((p, 'i' if r.get('keys') == 'Ids' else 'n', r['machine'].get('mem_limit_bytes') or 0,
                             {(m.get('size'), m['arm'], m['workload'], m['quantity']) for m in r['measurements']}))
    size, k, bound = key
    for p, keys, limit, have in _BOUNDED:
        if (keys, limit) == (k, bound):
            for arm in arms:
                if any({(size, arm, w, named), (size, other, w, named)} <= have for named in names_of(q)):
                    return p, arm
    return None


def span(values, form=num):
    values = list(values)
    if not values:
        return 'missing'
    lo, hi = form(min(values)), form(max(values))
    return lo if lo == hi else '%s to %s' % (lo, hi)


def bounded_sizes():
    """The stores under a limit: the two the text speaks of, and any other the rows hold of Supdb's arm beside FASTER."""
    return sorted({3_000_000, 10_000_000} | {z for b in BOUNDS for a in OURS for z in ROWS.sizes(a, b)})


def upto(most):
    return tuple(z for z in LADDER if z <= most)


def since(least):
    return tuple(z for z in LADDER if z >= least)


# The document.


class Item:
    """One item of the roadmap: its lines joined, and the line each character stood on."""

    def __init__(self, title, words):
        self.title = self.now = title
        self.figs, self.loud, self.why = [], [], None
        blocks, now = [], None
        for n, line in enumerate(open(DOC, encoding='utf-8'), 1):
            if line.startswith('- **'):
                now = []
                blocks.append(now)
            elif line.startswith('#') or (line.strip() and not line[0].isspace()):
                now = None
            if now is not None and line.strip():
                now.append((n, line.strip()))
        joined = [(' '.join(s for _, s in b), b) for b in blocks]
        flat = lambda s: re.sub(r'\W+', ' ', s).strip().lower()
        head = lambda s: re.match(r'- \*\*(.+?)\*\*', s)
        named = [t for t in joined if head(t[0]) and flat(head(t[0]).group(1)) == flat(title)]
        by_words = [t for t in joined if re.search(words, t[0])]
        self.text, self.at, self.of, self.body = '', [0], [0], 0
        if not named and not by_words:
            self.loud.append('!!! NOT FOUND in %s: no item titled "%s", and none with the words /%s/. Its cells are printed all the same.'
                             % (os.path.basename(DOC), title, words))
            return
        if not named:
            self.loud.append('!!! NO ITEM IS TITLED "%s" ANY MORE: this one was found by its words.' % title)
        self.text, block = (named or by_words)[0]
        self.at, self.of, pos = [], [], 0
        for n, s in block:
            self.at.append(pos)
            self.of.append(n)
            pos += len(s) + 1
        m = head(self.text)
        if m:
            self.now, self.body = m.group(1).rstrip('.'), m.end()

    def line(self, pos):
        return self.of[bisect.bisect_right(self.at, pos) - 1]

    def fig(self, pattern, fn, what):
        """A figure of the rows: `pattern`'s groups are the figure, the rest the words it stands between."""
        self.figs.append(Fig(self, pattern, what, fn=fn))

    def own(self, pattern, why, what, fn=None):
        """A figure with a command of its own; `fn` prints the cells rows could say it by, where there are any."""
        self.figs.append(Fig(self, pattern, what, fn=fn, why=why))

    def quote(self, pattern, otherwise):
        m = re.search(pattern, self.text)
        return m.group(1) if m else otherwise

    def show(self):
        print('\n## %s [%s]' % (self.now, '%s:%d' % (os.path.basename(DOC), self.of[0]) if self.text else 'NOT FOUND'))
        for s in self.loud:
            print(s)
        if self.text:
            self.passage()
        for f in self.figs:
            f.show()

    def passage(self):
        """The sentences that hold a figure, whole, each figure marked."""
        holes = sorted({h for f in self.figs for h in f.holes})
        cuts = [self.body] + [m.end() for m in re.finditer(r'(?<=[.!?])\s+(?=[A-Z`*(\[])', self.text) if m.end() > self.body]
        for start, end in zip(cuts, cuts[1:] + [len(self.text)]):
            inside = [h for h in holes if start <= h[0] and h[1] <= end]
            if inside:
                print(textwrap.fill(marked(self.text, start, end, inside).strip(), WIDTH, initial_indent='  | ', subsequent_indent='  | ',
                                    break_long_words=False, break_on_hyphens=False))


def marked(text, start, end, holes):
    out, pos = [], start
    for a, b in holes:
        if a >= pos:
            out += [text[pos:a], '<<', text[a:b], '>>']
            pos = b
    return ''.join(out + [text[pos:end]])


SHORTLY = []  # (where, the text's words, what the rows give), for the table at the end


class Fig:
    """One figure of the text, or a few that one reading gives together."""

    def __init__(self, item, pattern, what, fn=None, why=None):
        self.item, self.fn, self.why, self.what, self.pattern = item, fn, why, what, pattern
        self.lines, self.given = [], None
        m = re.search(pattern, item.text) if item.text else None
        self.holes = [m.span(g) for g in range(1, m.re.groups + 1) if m.group(g)] if m else []
        self.where = '%s:%d' % (os.path.basename(DOC), item.line(self.holes[0][0])) if self.holes else '(not in the text)'
        self.says = marked(item.text, m.start(), m.end(), self.holes) if self.holes else what

    # What a figure's function writes.

    def give(self, text):
        self.given = text

    def say(self, text):
        self.lines += textwrap.wrap(text, WIDTH - 8, subsequent_indent='  ', break_on_hyphens=False)

    def table(self, arms, other, w, q, sizes=None, bounds=(0,), view='lead', mean=False):
        """Prints the cells of one quantity, every size and both kinds of keys, and returns them. `mean` adds the rounds' geometric mean."""
        listed = (arms,) if isinstance(arms, str) else arms
        if sizes is None:
            sizes = sorted(set(LADDER) | {z for a in listed for z in ROWS.sizes(a, bounds[0])})
        got = Table({(z, k, b): cell(arms, other, w, q, z, k, b) for b in bounds for k in KEYS for z in sizes})
        got.view = view
        have = got.some()
        used = [a for a in listed if any(c.arm == a for c in have)] or [listed[0]]
        ours = ' or '.join(used)
        way = {(True, 'lead'): '%s over %s, above 1 %s is ahead' % (other, ours, other),
               (True, 'share'): '%s over %s, under 1 %s is ahead' % (ours, other, other),
               (False, 'lead'): "%s's over %s's, above 1 Supdb's is the longer" % (ours, other),
               (False, 'share'): "%s's over %s's, under 1 Supdb's is the longer" % (other, ours)}[RATE(q), view]
        self.lines.append('%s %s: %s; %s' % (w, q, way, span([c.n for c in have], str) + ' rounds' if have else 'NO CELL'))
        self.lines.append('%-26s' % '' + ''.join('%-19s' % short(z) for z in sizes).rstrip())
        for b in bounds:
            for k in KEYS:
                row = [got[z, k, b] for z in sizes]
                self.lines.append('  %-24s' % (KEYS[k] + (' ' + gib(b) if b else '')) + ''.join(
                    '%-19s' % (c.text(view) if c else 'missing') for c in row).rstrip())
                if mean and any(row):
                    self.lines.append('  %-24s' % "  the rounds' mean" + ''.join(
                        '%-19s' % (num(c.by(view, 'mean')) if c else '') for c in row).rstrip())
        self.standing(got, other)
        for a in used[1:]:
            self.say('%s stands for %s at %s' % (a, used[0], ', '.join(name(c.key) for c in have if c.arm == a)))
        where = lambda cells: 'every cell' if len(cells) == len(have) else ', '.join(name(c.key) for c in cells)
        ignored = [c for c in have if c.key[2] and c.arm == OURS[0] and c.path.endswith('-6bee8d8.json')]
        if ignored:  # Options::shared_index_slots: the index of the table that puts go to, asked for at the first of them
            self.say('!!! THE ARM IGNORED THE LIMIT in the rows of 6bee8d8, mended by 2a8b72d9a (handover/HANDOFF.txt, 7): %s%s' % (
                where(ignored), '. Its index was taken at the first put, and this pass has none (run.rs, absent.rs)' if w == 'read-absent' else ''))
        for count, need in sorted({c.few[1:] for c in have if c.few}):
            cells = [c for c in have if c.few and c.few[1:] == (count, need)]
            self.say('TOO FEW FOR THE QUANTILE: as few as %d %s in a round where %d are needed (figures.rs, samples_needed), at %s'
                     % (min(c.few[0] for c in cells), count, need, where(cells)))
        gone = {key: newest_with(listed, other, w, q, key) for key, c in got.items() if key[2] and not c}
        if any(gone.values()):
            self.say('!!! MISSING HERE AND HELD BY A COMMITTED ROW (give its commit after the others, with a comma): %s' % '; '.join(
                '%s by %s as %s' % (name(key), t[0][len(BENCH + 'runs/'):], t[1]) for key, t in gone.items() if t))
        uneven = [c for c in have if not c.paired]
        if uneven:
            self.say('NOT THE SAME ROUNDS in both arms, so no lowest and highest: %s' % where(uneven))
        return got

    def standing(self, got, other):
        """Who is ahead where, by the suite's rule."""
        kinds = {1: [], 0: [], -1: [], None: []}
        for c in got.some():
            kinds[c.side()].append(c)

        def listed(cells):
            per = {}
            for c in cells:
                per.setdefault(c.key[1:], []).append(short(c.key[0]) + ('*' if c.side() and c.every() else ''))
            return '; '.join('%s%s %s' % (KEYS[k], ' ' + gib(b) if b else '', ' '.join(v)) for (k, b), v in per.items()) or '-'
        parts = ['%s ahead: %s' % (other, listed(kinds[1])), 'level: %s' % listed(kinds[0]), 'Supdb ahead: %s' % listed(kinds[-1])]
        if kinds[None]:
            parts.append("unclear (the median, the rounds' mean): %s" % ', '.join(
                '%s (%s, %s)' % (name(c.key), num(c.by(got.view)), num(c.by(got.view, 'mean'))) for c in kinds[None]))
        if got.some():
            self.say(' | '.join(parts) + (' | * in every round' if kinds[1] or kinds[-1] else ''))

    def words(self, quoted, tests):
        """The sentence's words against the cells: [(what was asked, True, False or None where the cell is missing)]."""
        bad, gone = [n for n, t in tests if t is False], [n for n, t in tests if t is None]
        if bad:
            self.say('WORDS TURN, "%s": not so at %s' % (quoted, ', '.join(bad)))
        elif not gone:
            self.say('words "%s": hold' % quoted)
        elif len(gone) < len(tests):
            self.say('words "%s": hold where there is a cell; MISSING: %s' % (quoted, ', '.join(gone)))
        else:
            self.say('words "%s": NO CELL TO JUDGE THEM BY' % quoted)
        if bad and gone:
            self.say('  and missing: %s' % ', '.join(gone))

    def beside(self, rows):
        """Cells of the same pairs that the sentence does not name and Supdb is behind in, one line a quantity."""
        for arms, other, w, q, what in rows:
            cells = [c for z in LADDER for k in KEYS for c in [cell(arms, other, w, q, z, k)] if c]
            behind = [c for c in cells if c.side() == 1]
            if behind:
                self.say('not named by the text: %s leads %s at %s' % (other, what, ', '.join(
                    '%s %s%s' % (name(c.key), num(c.lead), '*' if c.every() else '') for c in behind)))
            elif not cells:
                self.say('not named by the text: %s beside %s, missing' % (what, other))

    def show(self):
        print('\n  %s  text: %s' % (self.where, self.says))
        if not self.holes:
            print('      !!! ITS WORDS ARE NOT IN THE TEXT: looked for /%s/' % self.pattern)
        if self.why:
            print('      stands on its own: %s' % ('as the one above' if self.item.why == self.why else self.why))
            self.item.why = self.why
        if self.fn:
            try:
                self.fn(self)
            except Exception:  # a cell of a shape not seen yet must not take the other figures with it
                self.lines += ['!!! THIS FIGURE WAS NOT COMPUTED:'] + traceback.format_exc().rstrip().splitlines()[-3:]
            print('      rows give: %s' % (self.given or 'NOTHING'))
        for line in self.lines:
            print('        ' + line)
        SHORTLY.append((self.where, self.says, '; by these rows '.join(s for s in ('on its own' if self.why else '', self.given or '') if s) or 'NOTHING'))


# The items.


def bound_beside_faster():
    it = Item('A bound beside FASTER', r'leads the full rewrite')
    cmd = it.quote(r'\((`bench/scripts/pair\.sh supdb-heldpartinplace faster.*?at `[0-9a-f]+`)\)', 'a pairing by bench/scripts/pair.sh')
    if '5a8db69c8' in cmd:
        cmd += ". That commit's supdb-heldpartinplace took at its first put an index no limit held, which 2a8b72d9a mended: the mixes are of the arm as it was"
    it.own(r'the shuffled load by (.+?) and the p99', cmd, 'the shuffled load')
    it.own(r'the p99 of its commits by (.+?),(?=\s)', cmd, 'the p99 of its commits')
    it.own(r'the mixes by (.+?), B', cmd, 'the mixes')
    it.own(r'point reads by (.+?) \(', cmd, 'point reads')

    def burst(f):
        got = f.table(OURS, FASTER, SWEEP, 'updates_per_s_upd100pct', bounded_sizes(), BOUNDS)
        ten = [(k, b) for b in BOUNDS for k in KEYS]
        f.give('at ten million FASTER leads it by %s' % ', '.join(
            '%s (%s %s)' % (num(got[10_000_000, k, b].lead) if got[10_000_000, k, b] else 'missing', KEYS[k], gib(b)) for k, b in ten))
        f.words("At ten million it leads the full rewrite's burst", got.leads((10_000_000,), bounds=BOUNDS))
        f.say('at the other sizes, which the sentence does not speak of, it leads at: %s' % holding(
            got.leads([z for z in bounded_sizes() if z != 10_000_000], bounds=BOUNDS)))
    it.fig(r"(At ten million.*?burst.*?)\.(?=\s)", burst, "the full rewrite's burst at ten million")
    it.show()


def absent_keys():
    it = Item('Absent keys beside FASTER near the limit', r'reads of keys the store does not hold')
    key, threads = (10_000_000, 'i', BOUNDS[1]), {'1': 'one', '2': 'two', '3': 'three'}

    def absent(f):
        got = {t: f.table(OURS, FASTER, 'read-absent', 'reads_per_s_%st' % t, bounded_sizes(), BOUNDS, 'share', mean=True) for t in threads}
        line = lambda what: ', '.join(num(got[t][key].by('share', what)) if got[t][key] else 'missing' for t in threads)
        f.give("%s by the rounds' geometric mean and %s by the medians, on one, two and three threads (%s)" % (line('mean'), line('lead'), name(key)))
        f.say("the sentence's figures were the rounds' GEOMETRIC MEAN and no median over median when it was written (4a5ef070e, from rows of three "
              'rounds): keep to it, or read both again')
        f.words('behind on each thread count', [('%s threads' % threads[t], got[t][key].mean > AHEAD if got[t][key] else None) for t in threads])
        for z in bounded_sizes():
            for b in BOUNDS:
                for k in KEYS:
                    slow = ['%s on %s' % (num(got[t][z, k, b].by('share', 'mean')), threads[t]) for t in threads
                            if got[t][z, k, b] and got[t][z, k, b].mean > AHEAD]
                    if slow and (z, k, b) != key:
                        f.say("behind too, and not in the text, by the rounds' mean: %s, %s" % (name((z, k, b)), ', '.join(slow)))
    it.fig(r'run at (\S+), (\S+) and (\S+) of FASTER', absent, 'absent keys on one, two and three threads')
    it.show()


def held_rate(f):
    """Whether both sides took the updates they were offered: beside a writer that fell behind, a read is another cell (run.rs, BESIDE_HELD)."""
    short_of, seen = [], False
    for w, rate in OFFERED.items():
        for z in LADDER:
            for k in KEYS:
                for arm in (ROWS.ours() or OURS[0], FASTER):
                    x = [v for v in ROWS.one(arm, w, 'updates_per_s', z, k) or [] if v]
                    seen = seen or bool(x)
                    if x and st.median(x) < 0.95 * rate:
                        short_of.append('%s %s %s (%d a second)' % (arm, w, name((z, k, 0)), st.median(x)))
    f.say('THE RATE OFFERED WAS NOT HELD by ' + ', '.join(short_of) if short_of else
          'both sides took the rate offered at every cell' if seen else 'no count of the updates taken')


def paced():
    it = Item('Reads and commits beside a paced writer', r"FASTER's reader leads Supdb's")
    large, small = since(1_000_000), upto(300_000)

    def reader(f):
        got = {w: f.table(OURS, FASTER, w, 'reads_per_s') for w in OFFERED}
        f.give('%s in a hundred from a million keys' % span(
            [(c.lead - 1) * 100 for w in got for c in got[w].some(large)], lambda v: '%.0f' % v))
        f.words('from a million keys', [('%s %s' % (w, n), t) for w in got for n, t in got[w].leads(large)])
        held_rate(f)
    it.fig(r"FASTER's reader leads Supdb's by (.+?) from (.+?) and", reader, "the reader's lead from a million keys")

    def below(f):
        per = [(z, [c for w in OFFERED for k in KEYS for c in [cell(OURS, FASTER, w, 'reads_per_s', z, k)] if c]) for z in small]
        every = [c for _, cells in per for c in cells]
        mean = lambda cells: math.exp(st.mean(math.log(c.lead) for c in cells))
        f.give("FASTER's rate %s of Supdb's on average below a million keys" % num(mean(every)) if every else 'missing')
        f.say("the geometric mean of a size's six cells (three rates, both kinds of keys), and the cells' own range: " + ', '.join(
            '%s %s (%s)' % (short(z), num(mean(c)), span([x.lead for x in c])) if c else '%s missing' % short(z) for z, c in per))
        f.words('level below on average', [('the sizes below a million', 1 / AHEAD <= mean(every) <= AHEAD if every else None)])
    it.fig(r'and is (.+?), and beside 10,000', below, 'the reader below a million keys')

    def tail(f):
        got = {w: f.table(OURS, FASTER, w, 'p999_us', view='share') for w in OFFERED}
        f.give("%s of Supdb's (numbers / ids) at three million beside 10,000 a second" % got['beside-10k'].at(3_000_000))
        cells = got['beside-10k'].some((3_000_000,))
        for c in cells:
            f.say("the rounds at %s, us: Supdb's %s; FASTER's %s" % (name(c.key), ' '.join(map(num, c.ours)), ' '.join(map(num, c.theirs))))
        if cells:
            f.say("where some of Supdb's rounds stand near FASTER's and the others at several times it, the cell has two shapes and a median of them is no "
                  'figure of either (CLAUDE.md, Measuring)')
    it.fig(r'its p99\.9 is (.+?) of Supdb', tail, 'the p99.9 beside 10,000 a second at three million')

    def few(f):
        got = f.table(OURS, FASTER, 'beside-10k', 'commit_p99_us')
        f.give('%s times' % got.span())
        f.words('at every size', got.leads(LADDER))
        if any(c.few for c in got.some()):
            f.say("the figure is of the LONGEST of the few commits a round has, and no p99, which the suite's own figures refuse: call it that, or quote the "
                  'passes of 100,000 a second alone')
    it.fig(r"commits is (.+?) FASTER's beside 10,000 a second", few, 'the commits beside 10,000 a second')

    def hundred(f):
        got = f.table(OURS, FASTER, 'beside-100k', 'commit_p99_us')
        f.give('%s times' % got.span())
        f.words('at every size', got.leads(LADDER))
        f.beside([(OURS, FASTER, 'beside-30k', 'commit_p99_us', "the longest commit beside 30,000 a second (15 a round)")])
    it.fig(r'a second and (.+?) beside 100,000(?:, (.+?))?\.(?=\s)', hundred, 'the commits beside 100,000 a second')
    it.show()


def scans_between(f):
    """Whether the arm beside FASTER scanned between its bursts in these rows: since ebb47759e it scans behind the last alone."""
    arm = ROWS.ours()
    if arm is None:
        f.say("no arm of FASTER's guarantee in these rows")
    elif any(ROWS.one(arm, SWEEP, 'entries_per_s_upd1pct', z, k) for z in LADDER for k in KEYS):
        f.say('%s scanned before and behind each burst in these rows, as the sentence has it' % arm)
    else:
        f.say('WORDS TURN, "after scans" and the item\'s title: in these rows %s scans behind its LAST burst alone (run.rs, scanned_at). Its burst of one '
              'percent follows the load and a pass of point reads, and the one of ten percent the burst before it and another such pass. No burst here '
              'follows a scan, as they did at 6bee8d8 and in the pairing at ae05b088d that docs/measurements.md holds' % arm)


def small_bursts():
    it = Item('Small bursts between scans', r'takes a burst that updates one percent of the keys')

    def one(f):
        got = f.table(OURS, FASTER, SWEEP, 'updates_per_s_upd1pct')
        f.give('%s at 10,000, %s at 100,000 (numbers / ids), %s from a million' % (got.at(10_000), got.at(100_000), got.span(since(1_000_000))))
        f.words('FASTER is ahead, at every size', got.leads(LADDER))
        scans_between(f)
    it.fig(r'one percent of the keys.{0,40}? at (.+?) the rate at 10,000 keys, (.+?) at 100,000,? and (.+?) from a million', one, 'the burst of one percent')

    def ten(f):
        got = f.table(OURS, FASTER, SWEEP, 'updates_per_s_upd10pct')
        f.give('%s at 10,000 (numbers / ids)' % got.at(10_000))
        f.beside([(OURS, FASTER, SWEEP, 'updates_per_s_upd10pct', 'the burst of ten percent (the text has 10,000 keys alone)'),
                  (OURS, FASTER, SWEEP, 'updates_per_s_upd100pct', 'the burst of every key')])
    it.fig(r'one of ten percent at (.+?) the rate at 10,000 keys', ten, 'the burst of ten percent')

    def third(f):
        ours, out = ROWS.ours() or OURS[0], []
        for who in (ours, FASTER):
            cells = []
            for z in LADDER:
                for k in KEYS:
                    x, how = ROWS.one(who, 'lag-burst', 'secs_upd1pct', z, k), ''
                    if not x:  # the rate says the same: the burst writes a hundredth of the keys
                        x, how = [0.01 * z / v for v in ROWS.one(who, SWEEP, 'updates_per_s_upd1pct', z, k) or [] if v], ' by its rate'
                    x = [v * 1000 for v in x if v]
                    cells.append('%s %s' % (name((z, k, 0)), '%s (%s-%s)%s' % (num(st.median(x)), num(min(x)), num(max(x)), how) if x else 'missing'))
                    if who == ours and z == 10_000:
                        out.append('%.2f' % st.median(x) if x else 'missing')
            f.say("%s's burst of one percent, ms: %s" % (who, ', '.join(cells)))
        f.give('%s ms at 10,000 keys (numbers / ids)' % ' / '.join(out))
        scans_between(f)
    it.fig(r'the smaller burst takes (.+?), the kernel', third, 'how long the burst of one percent takes at 10,000 keys')
    it.show()


def sync_of_a_load():
    it = Item('The sync that ends a scattered load', r'after 100,000 scattered keys takes')
    cmd = it.quote(r'\((`SUPDB_DRAIN_STEPS=1`.*?at `[0-9a-f]+`)\)', 'a probe under SUPDB_DRAIN_STEPS=1')
    it.own(r'after 100,000 scattered keys takes (.+?), (.+?) FASTER', cmd, "the sync, and FASTER's")
    it.own(r'(\S+) to sort the table, (\S+) to copy it .+?, (near half) of that .+?, (\S+) to write the file, and (.+?) for every sync', cmd, 'its parts')
    it.own(r'Without the copy it is (.+?) shorter at 10,000 keys, (.+?) at 100,000, (.+?) at 300,000 and (.+?) longer at a million',
           'a probe, and THE SENTENCE NAMES NO COMMAND OF ITS OWN: what ran without the copy is not said (CLAUDE.md, Writing)', 'without the copy')
    it.show()


def shuffled_in_memory():
    it = Item('The shuffled load beside FASTER in memory', r"it trails FASTER's from")
    cmd = it.quote(r'\((`bench run --scale full.*?at `[0-9a-f]+`)\)', 'four rounds of bench run at 2a8b72d9a')
    if '--bottom 3000000' in cmd:
        cmd += '. IT RAN AT THREE MILLION KEYS ALONE: "from 100,000 keys up" and "at every size" rest on the wider run of bench/ARMS.md, "Supdb under FASTER\'s guarantee"'

    def rows(f):
        arm = ROWS.ours()
        if arm is None:
            f.say("no arm of FASTER's guarantee in memory in these rows: every cell below is MISSING")
        elif arm != OURS[0]:
            f.say('!!! NOT TO BE USED FOR THE SENTENCE: these rows hold %s in memory and not %s, the arm the sentence is about. Its merge runs on past the clock, '
                  'so the shuffled load below is another' % (arm, OURS[0]))
        got = f.table(OURS, FASTER, 'load-shuffled', 'ops_per_s', view='share')
        ordered = f.table(OURS, FASTER, 'load', 'ops_per_s', view='share')
        f.give("%s of FASTER's rate at three million (numbers / ids), by %s" % (got.at(3_000_000), arm or 'no arm'))
        if arm == OURS[0]:
            f.words('from 100,000 keys up', got.leads(since(100_000)) + got.not_behind(upto(30_000)))
            f.words('the ordered load leads at every size', ordered.ours_ahead(LADDER))
            f.say('the rows to name: %s' % (', '.join(sorted({c.path[len(BENCH):] for c in got.some()})) or 'none'))
    it.own(r"it trails FASTER's from (.+?) up: (\S+) of its rate at three million consecutive numbers and (\S+) over random ids, where the ordered "
           r'load leads (at .+?)\.(?=\s)', cmd + '. Rows that hold supdb-heldpartinplace in memory can take its place', "its share of FASTER's rate", rows)
    it.own(r'the load alone is (.+? times) as fast', cmd + '; no row that holds one of the two arms can say it', 'left to a merge behind it')
    it.show()


def longest_commits():
    it = Item('The longest commits of a scattered load', r'One commit in a hundred takes')

    def load(f):
        got = f.table(OURS, FASTER, 'load-shuffled', 'commit_p99_us')
        f.give('%s at 100,000, %s at 300,000, %s at a million, %s at three (numbers / ids)' % tuple(map(got.at, since(100_000))))
        f.words("longer than FASTER's at every size", got.leads(LADDER))
        if ROWS.ours() == OURS[0]:
            f.say('%s writes its partitions inside the load; supdb-heldinplace, which the text was read from at 6bee8d8, leaves that to a merge behind it' % OURS[0])
        elif ROWS.ours():
            f.say('%s leaves its merges running behind the load; %s writes its partitions inside it, and its commits are another cell' % (ROWS.ours(), OURS[0]))
    it.fig(r"longer than FASTER's (at .+?): (.+?) as long at 100,000 keys, (.+?) at 300,000,? and (.+?) at a million,? and (.+?) at three",
           load, "the scattered load's commits")

    def reader(f):
        got = f.table(OURS, FASTER, 'beside-rewrite', 'commit_p99_us')
        f.give('%s times from 100,000 keys' % got.span(since(100_000)))
        f.words('from 100,000 keys', got.leads(since(100_000)) + got.not_behind(upto(30_000)))
    it.fig(r'Beside the reader of a full rewrite it takes (.+?) as long from (.+?)\.(?=\s)', reader, 'beside the reader of a full rewrite')
    it.show()


def scans_after_reads():
    it = Item('Scans after many point reads', r'runs at \S+ and \S+ of LMDB')
    where = 'docs/measurements.md, "The block cache\'s budget grows into the room": '
    it.own(r'runs at (\S+) and (\S+) of LMDB', where + 'pair.sh supdb lmdb-nordahead 3000000 --bound 1073741824 --passes read,scan,lag --reps 2, at 6ad03f8a6',
           'the pass after a full rewrite')
    it.own(r'run at (.+?) of their rate while', where + '0.94 million a second against 1.26, bench run --scale ooc --bound 1073741824 --arms supdb ... --passes '
           'load,lag,beside, at 2e3f4535d and 15b5e3a39', 'the point reads after the scans')
    it.show()


def rewrite_keeps_copies():
    it = Item("A rewrite in memory with no read before it keeps the scans' copies", r'while the copies scans read are kept current')
    cmd = it.quote(r'\((`bench/scripts/pair\.sh SUPDB_REWARM=none.*?at `[0-9a-f]+`)\)', 'a pairing by bench/scripts/pair.sh')
    it.own(r'three million keys takes (.+?) while', cmd, 'the rewrite with the copies kept')
    it.own(r'kept current, and (.+?) where', cmd, 'the rewrite where they are given up')
    it.own(r'scans after it (.+?) \(', cmd, 'the scans after it')
    it.show()


def buffered_bursts():
    it = Item('Buffered bursts', r'RocksDB without a sync leads the burst')
    rate = 'updates_per_s_upd%spct'

    def ten(f):
        got = f.table(NOSYNC, TUNED, SWEEP, rate % 10)
        ahead = [t for _, t in got.leads(LADDER) if t]
        f.give('at %d of %d cells, by up to %s' % (len(ahead), len(got.some()), got.top()) if got.some() else 'missing')
        f.say('"RocksDB without a sync" is %s: of the three it alone gave the text\'s figures at 6bee8d8' % TUNED)
        keeps = [p for p, r in ROWS.rows() if '/full/' in p and r.get('rocksdb_keeps')]
        if keeps:
            whole = [c for z in LADDER for k in KEYS for c in [cell(NOSYNC, MEMTABLE, SWEEP, rate % 10, z, k)] if c]
            lead = [c for c in whole if c.lead > AHEAD]
            f.say("!!! BY THE SUITE'S OWN RULE ANOTHER ARM STANDS FOR RocksDB IN THESE ROWS, %s (they say `rocksdb_keeps`; bench/src/cells.rs, rocksdb_in): it leads this "
                  'burst at %s. Name the arm in the sentence' % (MEMTABLE, '%d of %d cells%s' % (
                      len(lead), len(whole), ', by up to %s' % num(max(c.lead for c in lead)) if lead else '') if whole else 'missing cells alone'))
        f.beside([(NOSYNC, c, SWEEP, rate % 10, 'the same burst') for c in (SMALL, MEMTABLE)])
    it.fig(r'ten percent of the keys, after scans, (.+?), by (.+?), and the burst', ten, 'the burst of ten percent')

    def one(f):
        got = f.table(NOSYNC, TUNED, SWEEP, rate % 1)
        f.give('by up to %s; %s at 30,000, %s at 10,000 (numbers / ids)' % (got.top(), got.at(30_000), got.at(10_000)))
        f.words('from 30,000 keys', got.leads(since(30_000)) + got.not_behind((10_000,)))
        far = max(got.some(), key=lambda c: c.lead, default=None)
        f.words('the furthest at three million', [(name(far.key) if far else 'any size', far.key[0] == 3_000_000 if far else None)])
        f.beside([(NOSYNC, c, SWEEP, rate % 1, 'the same burst') for c in (SMALL, MEMTABLE)])
    it.fig(r'the burst of one percent from (.+?), by (.+?)\.(?=\s)', one, 'the burst of one percent')

    def whole(f):
        got = f.table(NOSYNC, TUNED, SWEEP, rate % 100)
        f.give('%s leads at %s' % (TUNED, holding(got.leads(LADDER))))
        f.words('level or ahead but over random ids to 100,000 keys', got.not_behind(LADDER, 'n') + got.not_behind(since(300_000), 'i')
                + got.leads(upto(100_000), 'i'))
        f.beside([(NOSYNC, MEMTABLE, SWEEP, rate % 100, 'the same burst')])
    it.fig(r"full rewrite is (.+?), and trails", whole, 'the full rewrite')

    def small(f):
        got = f.table(NOSYNC, SMALL, SWEEP, rate % 100)
        f.give('by up to %s to a million keys, %s at three million (numbers / ids)' % (got.top(upto(1_000_000)), got.at(3_000_000)))
        f.words('trails to a million keys, and not at three', got.leads(upto(1_000_000)) + got.not_behind((3_000_000,)))
    it.fig(r'small write buffers by (.+? times) to (.+? keys)', small, 'the full rewrite beside small write buffers')

    def durable(f):
        got = {p: f.table(DURABLE, 'rocksdb-tuned', SWEEP, rate % p, view='share') for p in (1, 10, 100)}
        late = [got[1][z, 'i', 0] for z in since(1_000_000)]
        f.give('%s at a million random ids and %s at three million' % tuple(num(c.by('share')) if c else 'missing' for c in late))
        f.words('behind in the burst of one percent over random ids from a million keys', got[1].leads(since(1_000_000), 'i'))
        f.words('level or ahead in every other', [('%d%% of the keys, %s' % (p, n), t) for p in got for k in KEYS for n, t in got[p].not_behind(
            LADDER if (p, k) != (1, 'i') else upto(300_000), k)])
        f.beside([(DURABLE, 'rocksdb-tuned-' + s, SWEEP, rate % p, "the durable arm's burst of %d%%" % p) for s in ('smallbuffers', 'memtable') for p in (1, 10, 100)])
    it.fig(r"durable arm's bursts are (.+?), (\S+) and (\S+);", durable, "the durable arm's bursts")

    def plain(f):
        got = {p: f.table(DURABLE, 'rocksdb-plain', SWEEP, rate % p, view='share') for p in (1, 10)}
        f.give('%s at 10,000 keys' % span(c.by('share') for p in got for c in got[p].some((10_000,))))
        f.beside([(DURABLE, 'rocksdb-plain', SWEEP, rate % p, "the durable arm's burst of %d%%" % p) for p in (1, 10, 100)])
    it.fig(r"those of one and ten percent run at (.+?) of `rocksdb-plain`", plain, 'beside rocksdb-plain at 10,000 keys')
    it.show()


def buffered_beside_lmdb():
    it = Item('The buffered arm against LMDB without sync', r'LMDB leads the ordered load up to')

    def load(f):
        got = f.table(NOSYNC, LMDB, 'load', 'ops_per_s')
        f.give('by up to %s; %s at a million and %s at three (numbers / ids)' % (got.top(), got.at(1_000_000), got.at(3_000_000)))
        f.words('up to a million keys', got.leads(upto(1_000_000)) + got.not_behind((3_000_000,)))
    it.fig(r'LMDB leads the ordered load up to (.+?), by (.+?), and', load, 'the ordered load')

    def commits(f):
        got = f.table(NOSYNC, LMDB, 'load', 'commit_p99_us')
        f.give('%s times as long' % got.span())
        f.words('at every size', got.leads(LADDER))
    it.fig(r"p99 of its commits (at .+?), Supdb's (.+?) as long", commits, "the ordered load's commits")

    def tail(f):
        got = f.table(NOSYNC, LMDB, 'beside-rewrite', 'p999_us')
        f.give('%s times to 300,000 keys' % got.span(upto(300_000)))
        f.words('to 300,000 keys', got.leads(upto(300_000)) + got.not_behind(since(1_000_000)))
    it.fig(r"p99\.9 of Supdb's reads is (.+?) LMDB's to (.+? keys)", tail, 'the p99.9 beside a rewrite')

    def ahead(f):
        got = {what: f.table(NOSYNC, LMDB, 'beside-rewrite', q, view='share') for what, q in (('rate', 'reads_per_s'), ('p99', 'p99_us'))}
        count = lambda t: '%d of %d cells' % (sum(1 for _, a in t.ours_ahead(LADDER) if a), len(t.some())) if t.some() else 'missing cells alone'
        f.give('its rate ahead at %s and its p99 at %s, by more than 5%%' % (count(got['rate']), count(got['p99'])))
        for what in got:
            f.say('its %s behind at: %s' % (what, holding(got[what].leads(LADDER))))
    it.fig(r'its rate and its p99 ahead (at .+?)\.(?=\s)', ahead, 'the rate and the p99 beside a rewrite')

    def scans(f):
        got = f.table(NOSYNC, LMDB, SWEEP, 'entries_per_s_upd100pct', view='share', mean=True)
        f.give('%s (numbers / ids) at three million keys' % got.at(3_000_000))
        f.words('LMDB leads the scans after a full rewrite of three million keys, and at no smaller size',
                got.leads((3_000_000,)) + got.not_behind(upto(1_000_000)))
        other = [cell('supdb-ingest', LMDB, SWEEP, 'entries_per_s_upd100pct', 3_000_000, k) for k in KEYS]
        f.say("supdb-ingest's, which is not the buffered arm the item is about: %s" % ' / '.join(num(c.by('share')) if c else 'missing' for c in other))
    it.fig(r"after a full rewrite of (.+?), where Supdb's run at (\S+) of its rate, and at (\S+) over random ids", scans, 'the scans after a full rewrite')

    def shuffled(f):
        rate = f.table(NOSYNC, LMDB, 'load-shuffled', 'ops_per_s', view='share')
        p99 = f.table(NOSYNC, LMDB, 'load-shuffled', 'commit_p99_us', view='share')
        f.give("%s times LMDB's rate, and LMDB's p99 %s times its" % (rate.span(), p99.span()))
        f.words('Supdb leads the shuffled load at every size', rate.ours_ahead(LADDER))
        f.words('and its tail', p99.ours_ahead(LADDER))
        f.beside([(NOSYNC, LMDB, SWEEP, 'updates_per_s_upd%spct' % p, 'the burst of %s%% of the keys' % p) for p in (1, 10, 100)]
                 + [(NOSYNC, LMDB, SWEEP, 'entries_per_s_upd%spct' % p, 'the scans after %s%% of the keys' % p) for p in (0, 1, 10)]
                 + [(NOSYNC, LMDB, 'beside-rewrite', 'commit_p99_us', "the p99 of the rewrite's commits beside the reader")])
    it.fig(r'Supdb leads the shuffled load and its tail (at .+?)\.(?=\s)', shuffled, 'the shuffled load')
    it.show()


PASSAGES = (bound_beside_faster, absent_keys, paced, small_bursts, sync_of_a_load, shuffled_in_memory, longest_commits, scans_after_reads,
            rewrite_keeps_copies, buffered_bursts, buffered_beside_lmdb)


def main(argv):
    global ROWS
    if not 1 <= len(argv) <= 2:
        sys.exit('usage: faster.py SHORT [LIMITED[,LIMITED...]]')
    ROWS = All(argv[0], argv[1] if len(argv) > 1 else None)
    print('# The figures of ROADMAP.md beside FASTER and of the buffered arm: rows in memory at %s, under a limit at %s' % (argv[0], argv[-1]))
    for p, r in ROWS.rows():
        sizes, bound = sorted({m.get('size') for m in r['measurements'] if m.get('size')}), r['machine'].get('mem_limit_bytes') or 0
        print('  %s: %s %s, %s' % (p[len(BENCH):], KEYS['i' if r.get('keys') == 'Ids' else 'n'], gib(bound), ' '.join(map(short, sizes))))
        for arm, why in r.get('left_out') or []:
            if arm in ARMS and why.startswith(READ_UNDER if bound else READ):
                print('    LEFT OUT of it: %s, %s' % (arm, why))
    for s in ROWS.sets:
        held = {}
        for p, r in s.rows:
            for z, arm in {(m.get('size'), m['arm']) for m in r['measurements'] if m.get('size') and m['arm'] in ARMS}:
                held.setdefault((z, 'i' if r.get('keys') == 'Ids' else 'n', r['machine'].get('mem_limit_bytes') or 0), {}).setdefault(arm, []).append(p)
        for key, arms in sorted(held.items()):
            twice = sorted(a for a, ps in arms.items() if len(ps) > 1)
            if twice:
                print('!!! TWO ROWS OF ONE COMMIT hold %s at %s: the newest is read, %s' % (
                    ', '.join(twice), name(key), max((p for a in twice for p in arms[a]), key=os.path.basename)[len(BENCH):]))
    for where, part in (('in memory', '/full/'), ('under a limit', '/ooc/')):
        if not any(part in p for p, _ in ROWS.rows()):
            print('!!! NO ROW %s AT THIS COMMIT: every cell of them below is missing' % where.upper())
    for b in (0,) + BOUNDS:
        have = [a for a in OURS if a in ROWS.arms(b)]
        print('  the arm beside FASTER %s: %s%s' % (gib(b), ', then '.join(have) or 'NONE', '' if FASTER in ROWS.arms(b) else ', AND NO FASTER'))
    for passage in PASSAGES:
        try:
            passage()
        except Exception:
            print('\n!!! %s WAS NOT COMPUTED:' % passage.__name__)
            traceback.print_exc(file=sys.stdout)
    print('\n## In short: the text, and what these rows give')
    for where, says, given in SHORTLY:
        print(textwrap.fill('%s  %s  ->  %s' % (where, says, given), WIDTH, initial_indent='  ', subsequent_indent='      ',
                            break_long_words=False, break_on_hyphens=False))


if __name__ == '__main__':
    main(sys.argv[1:])
