#!/usr/bin/env python3
"""evidence.py SHORT [LIMITED]: every figure of ROADMAP.md that comes from a result row, in its opening and from its first
"### Evidence" on, computed again from the rows.

    python3 evidence.py 6bee8d8 2a8b72d     the rows most passages rest on
    python3 evidence.py 4c44eb6 31ad7f1     the rows README.md names, which the passages of `bench cells --fixed` rest on
    python3 evidence.py RELEASE             the release's rows, all of one commit

SHORT    the commit of the rows in memory, of the long rows, the first version's and the held-out one.
LIMITED  the commit of the rows under a limit; SHORT where it is left out; several with commas; or `newest`. A store under a limit
         (key shape, limit, size) that no row of LIMITED holds is read from the newest row in bench/runs/ooc that holds it, which is how
         ROADMAP.md's opening defines "the bounded rows", and what is read so says [its commit].

For each passage: its title and line, its sentences as the document has them now with each figure in <<...>>, and under each figure what the
text says, what these rows give, and every cell behind it. Where the text rests on the rows README.md names, those are computed beside these,
so the way a figure is read stays proved whatever rows are asked for. Two ways of reading a pair of arms occur:
    medians   the median of one arm over the median of the other (the lowest and the highest round in brackets)
    rounds    the geometric mean of the rounds' factors, which `bench cells --fixed` prints and judges by
`bench cells --fixed` is computed as bench/src/cells.rs does it (render_fixed, between, best_fixed, standing, regret, far_behind) over what
bench/src/figures.rs makes of a row (comparisons); `p_program` holds those functions to be the ones this was written from. Nothing is written,
and a missing cell or a sentence that has changed is said and ends nothing. The last lines are every figure in one table."""
import sys

sys.dont_write_bytecode = True
import glob, hashlib, json, math, os, re, statistics as st, subprocess, textwrap, traceback

sys.path.insert(0, '/tmp/claude-0/s/040353616836/scratchpad/fill')
from rows import BENCH, Rows  # noqa: E402

REPO = '/home/user/supdb/'
DOC = REPO + 'ROADMAP.md'
KN = {'n': 'numbers', 'i': 'ids'}
GIB, QUART = 2**30, 5 * 2**28
PAIR = 16 + 100  # a key and a value of the suite's, which figures.rs `store_to_bound` counts a store by
ALL_SIZES = [10000, 30000, 100000, 300000, 1000000, 3000000]
NUM = r'\d+(?:\.\d+)?'
COUNT = {'no': 0, 'one': 1, 'two': 2, 'three': 3, 'four': 4, 'five': 5, 'six': 6, 'seven': 7, 'eight': 8, 'nine': 9, 'ten': 10}


def size_name(z):
    return f'{z // 1000000}M' if z >= 1000000 else f'{z // 1000}K'


def bound_name(b):
    return 'in memory' if not b else f'under {b / GIB:g} GiB'


def short_of(path):
    return re.search(r'-([0-9a-f]{7,})\.json$', path).group(1)


def rel(path):
    return path[len(REPO):] if path.startswith(REPO) else path


def last(path):
    parts = path.split('/')
    return '/'.join(parts[-3 if 'first-version' in parts else -2:])


# ---------------------------------------------------------------------------------------------------------------- the document


class Block:
    """A stretch of the document as one line of text, with the line of the file each of its characters stands on."""

    def __init__(self, first, lines, head=''):
        self.first, self.head, self.text, self.at = first, head, '', []
        for i, l in enumerate(lines):
            l = l.strip()
            if l:
                add = (' ' if self.text else '') + l
                self.text += add
                self.at += [first + i] * len(add)
        m = re.match(r'- \*\*(.+?)\*\*\s*', self.text)
        self.title = m.group(1) if m else ''
        self.body = m.end() if m else 0

    def sentences(self):
        out, a = [], self.body
        for m in re.finditer(r'(?<=[.!?])\s+(?=["`*(\[]*[A-Z])', self.text):
            if m.start() > a:
                out.append((a, m.start()))
                a = m.end()
        out.append((a, len(self.text)))
        return out


def document():
    lines = open(DOC).read().split('\n')
    blocks, head, cur, n0 = [], '', [], 0
    for n, l in enumerate(lines + ['#'], 1):
        if (l.startswith(('#', '- **')) or not l.strip()) and cur:
            blocks.append(Block(n0, cur, head))
            cur = []
        if l.startswith('#'):
            head = l
        elif l.strip():
            if not cur:
                n0 = n
            cur.append(l)
    return blocks


BLOCKS = document()
TITLE = ['']
TABLE = []  # (title, figure, what the text says, what these rows give, verdict)


def wrap(text, by='    ', width=150):
    for l in textwrap.wrap(text, width, break_long_words=False, break_on_hyphens=False) or ['']:
        print(by + l)


def say(t, by='       '):
    print(by + t)


def item(title, pats, name=None, words=None):
    """Prints a passage's head and its sentences with the figures marked, and gives the figures' own text by their key. `title` begins the
    item's bold title; `words` finds a block that has none. `pats`: (key, a pattern of one group)."""
    found = [b for b in BLOCKS if (b.title.startswith(title) if words is None else re.search(words, b.text))]
    print('\n' + '=' * 150)
    TITLE[0] = name or title
    if not found:
        print(f'## {name or title} [ROADMAP.md: !!! NOT FOUND: no item of this title stands in the document now]')
        return {}
    b = found[0]
    print(f'## {name or b.title} [ROADMAP.md:{b.first}]' + (f'   !!! {len(found)} ITEMS OF THIS TITLE' if len(found) > 1 else ''))
    spans, said = [], {}
    for key, rx in pats:
        m = re.search(rx, b.text)
        if m:
            spans.append((m.start(1), m.end(1)))
            said[key] = m.group(1)
        else:
            print(f'  !!! NOT FOUND in the item: the words of its figure "{key}" (/{rx}/): the text has changed')
    for a, z in b.sentences():
        inside = sorted({s for s in spans if a <= s[0] < z})
        if not inside:
            continue
        t, at = '', a
        for x, y in inside:
            t += b.text[at:x] + '<<' + b.text[x:y] + '>>'
            at = y
        wrap(f'{t + b.text[at:z]}', f'  {b.at[a]}| ')
    return said


def holds(said, x):
    """Whether a number the text has is this one, rounded as the text rounds: True, False, or the words of a figure rounded twice."""
    m = re.fullmatch(r'-?\d+(?:\.(\d+))?', said or '')
    if x is None or not m:
        return None
    d = len(m.group(1) or '')
    if abs(float(said) - x) <= 0.5 * 10**-d + 1e-9:
        return True
    return f'ROUNDED TWICE: it is {x:.{d + 2}f}' if abs(float(said) - round(x, d + 1)) <= 0.5 * 10**-d + 1e-9 else False


def verdict(v):
    return v if isinstance(v, str) else {True: 'AS IN THE TEXT', False: 'NOT AS IN THE TEXT', None: 'to be read by eye'}[v]


def fig(key, said, gives, x=None, named=(), how=None, gone=None, also=()):
    """One figure: what the text says and what these rows give. `x` answers it for these rows, a number, or True or False where words are
    held; `named` does for the rows README names, where the text rests on them: ([x], words). `gone`: no cell here answers it, which is so
    by itself where `gives` begins with MISSING. `also`: the figure over what the sentence speaks of too and does not set apart, as ids
    beside numbers or the arm that stands for an engine: [(words, x)], None where that is missing."""
    def judge(x):
        return x if isinstance(x, (bool, str)) else holds(said, x)
    if said is None:
        v = '!!! NOT IN THE TEXT'
    elif gives.startswith('MISSING') if gone is None else gone:
        v = 'MISSING'
    else:
        v = verdict(judge(x))
    for what, y in also if said is not None else ():
        w = 'MISSING' if y is None else verdict(judge(y))
        v = f'NOT AS IN THE TEXT {what}; else {v}' if w.startswith('NOT') and v.startswith('AS IN') else v if w == v else f'{v}; {what} {w}'
    line = f'  -- {key}: the text says <<{said if said is not None else "(not found)"}>>; these rows give {gives}'
    more = ''
    if named:
        w = verdict(judge(named[0]))
        more = f"; README's rows give {named[1]}: {w}"
    print(f'{line}   [{"*** " if v.startswith("NOT") else ""}{v}{more}]')
    if how:
        wrap(how, '       ')
    TABLE.append((TITLE[0], key, said, gives, v + more))


# -------------------------------------------------------------------------------------------------------------------- the rows


def normal(r):
    """A row under the names the program gives it as it reads one (row.rs: mix_today, and the lag sweep's first point)."""
    for m in r.get('measurements', []):
        x = re.fullmatch(r'(ycsbs?)-([A-F])', m['workload'])
        if x:
            m['workload'] = {'ycsb': 'mix100', 'ycsbs': 'mix100s'}[x[1]] + '-' + x[2]
        if m['workload'] == 'scan-lag' and m['quantity'].endswith('_lag0pct'):
            m['quantity'] = m['quantity'][: -len('lag0pct')] + 'upd0pct'
    return r


READ, LOOKED = {}, {}


def load(p):
    if p not in READ:
        READ[p] = normal(json.load(open(p)))
    return READ[p]


def look(p):
    """A row's samples by (arm, size, workload, quantity)."""
    if p not in LOOKED:
        LOOKED[p] = {(m['arm'], m.get('size'), m['workload'], m['quantity']): m['samples'] for m in load(p)['measurements']}
    return LOOKED[p]


def keys_of(p):
    return 'i' if load(p).get('keys') == 'Ids' else 'n'


def limit_of(r):
    return r['machine'].get('mem_limit_bytes') or 0


def bound_of(p):
    return limit_of(load(p))


def sizes_of(p):
    return sorted({m['size'] for m in load(p)['measurements'] if m.get('size')})


def arms_of(p):
    return {m['arm'] for m in load(p)['measurements']}


OOC = sorted(glob.glob(BENCH + 'runs/ooc/*.json'), key=os.path.basename, reverse=True)
STORES = [(k, b, z) for k in 'ni' for b in (GIB, QUART) for z in (3000000, 10000000)]


def newest(k, b, z, arm='supdb'):
    return next((p for p in OOC if (keys_of(p), bound_of(p)) == (k, b) and z in sizes_of(p) and arm in arms_of(p)), None)


SHORT = sys.argv[1] if len(sys.argv) > 1 else '6bee8d8'
LIMITED = sys.argv[2] if len(sys.argv) > 2 else SHORT
BASE = Rows(SHORT, LIMITED.split(',')[0])  # the library's: the rows in memory, the long rows, the first version's, the held-out one
MEMORY = [p for p, _ in BASE.rows if '/full/' in p]
ASKED = [] if LIMITED == 'newest' else sorted({p for s in LIMITED.split(',') for p in glob.glob(f'{BENCH}runs/ooc/*-{s[:7]}.json')})
CHOSEN = {}  # (keys, limit, size) -> the rows it is read from, the two halves of one where a row is split by what a commit survives
for store in STORES + sorted({(keys_of(p), bound_of(p), z) for p in ASKED for z in sizes_of(p)} - set(STORES)):
    here = [p for p in ASKED if (keys_of(p), bound_of(p)) == store[:2] and store[2] in sizes_of(p)]
    mine = [p for p in here if 'supdb' in arms_of(p)]
    p = max(mine, key=os.path.basename) if mine else newest(*store)
    CHOSEN[store] = ([p] if p else []) + [q for q in here if q not in mine]
LIMITS = sorted({p for ps in CHOSEN.values() for p in ps}, key=os.path.basename)
TWICE = {}  # (keys, size) -> the newest row in memory that holds the default there, where the commit has more than one
for p in MEMORY:
    for z in sizes_of(p) if 'supdb' in arms_of(p) else ():
        TWICE.setdefault((keys_of(p), z), []).append(p)
TWICE = {s: sorted(ps, key=os.path.basename) for s, ps in TWICE.items() if len(ps) > 1}


def readme_rows():
    """The rows README.md names, by the tag that names them."""
    text = open(REPO + 'README.md').read()
    return {t: re.findall(r'bench/runs/\S+?\.json', body) for t, body in re.findall(r'<!-- ([a-z-]+): (bench/runs/[^>]*?) -->', text)}


NAMED = readme_rows()


class Source:
    """The rows a figure is read over: those README.md names under a tag, or these, each store under a limit from the row chosen for it."""

    def __init__(self, name, paths, mine):
        self.name, self.paths, self.mine = name, paths, mine

    def takes(self, p, z):
        """Whether a store is read from this row: of these rows a store is read from one alone."""
        if not self.mine:
            return True
        if bound_of(p):
            return p in CHOSEN.get((keys_of(p), bound_of(p), z), [])
        return p not in TWICE.get((keys_of(p), z), [])[:-1]

    def row(self, k, b, z, arms=('supdb',)):
        return next((p for p in self.paths if (keys_of(p), bound_of(p)) == (k, b) and z in sizes_of(p) and self.takes(p, z) and set(arms) <= arms_of(p)), None)


def there(paths):
    return [REPO + p for p in paths if os.path.exists(REPO + p)]


README_N, README_I = (Source(f"README's `{t}:`", there(NAMED.get(t, [])), False) for t in ('rows', 'ids'))
THESE_N, THESE_I = (Source(f'these rows, {KN[k]}', [p for p in MEMORY + LIMITS if keys_of(p) == k], True) for k in 'ni')
THESE = Source('these rows, both', MEMORY + LIMITS, True)
FOUR = [(README_N, 'n'), (README_I, 'i'), (THESE_N, 'n'), (THESE_I, 'i')]


def tag(p):
    """[commit] of a row that is not of the commits asked for."""
    return '' if not p or p in ASKED or p in MEMORY else f' [{short_of(p)}]'


def standing(f):
    """cells.rs `standing` over the rounds' factors."""
    if sum(math.log(x) - math.log(1.05) for x in f) > 0:
        return 'won' if all(x >= 0.95 for x in f) else 'mixed win'
    if sum(-math.log(x) - math.log(1.05) for x in f) > 0:
        return 'lost' if all(1 / x >= 0.95 for x in f) else 'mixed loss'
    return 'level'


class Ratio:
    """Two arms in a cell, read both ways: x over y, or y over x where less is better (`up` False)."""

    def __init__(self, x, y, up=True):
        f = [(u / v if up else v / u) for u, v in zip(x, y) if u and v]
        self.n = len(f)
        mx, my = st.median(x), st.median(y)
        self.med = (mx / my if up else my / mx) if mx and my else None
        self.gm = math.exp(sum(map(math.log, f)) / len(f)) if f else None
        self.lo, self.hi = (min(f), max(f)) if f else (None, None)
        self.word = standing(f) if f and len(x) == len(y) == len(f) else 'unpaired'

    def medians(self):
        return 'no median above zero' if self.med is None or self.lo is None else f'{self.med:.2f} ({self.lo:.2f}-{self.hi:.2f})'

    def rounds(self, word=True):
        if self.gm is None:
            return 'no round to compare'
        return f'rounds {self.gm:.2f} ({self.lo:.2f}-{self.hi:.2f}), medians {two(self.med)}' + (f', {self.word}' if word else '')


def two(x):
    return 'none' if x is None else f'{x:.2f}'


def pair_in(p, z, a, c, w, qs, up=True):
    """A Ratio of arm a over arm c in a row, by the first of the quantities both hold; None where the row has it not."""
    if p:
        d = look(p)
        for q in qs:
            x, y = d.get((a, z, w, q)), d.get((c, z, w, q))
            if x and y:
                return Ratio(x, y, up)
    return None


def both_in(k, z, a, c, w, q):
    """Two arms in memory: (Ratio, row) of the newest of these rows that holds both. Older rows name a pass of one thread without `_1t`."""
    for p in sorted(MEMORY, key=os.path.basename, reverse=True):
        if keys_of(p) == k:
            t = pair_in(p, z, a, c, w, (q, q.removesuffix('_1t')))
            if t:
                return t, p
    return None, None


def samples(k, b, z, arm, w, q):
    """An arm's rounds: in memory of the newest of these rows that holds them, under a limit of the row chosen for the store."""
    for p in sorted(MEMORY, key=os.path.basename, reverse=True) if not b else CHOSEN.get((k, b, z), []):
        if keys_of(p) == k and look(p).get((arm, z, w, q)):
            return look(p)[arm, z, w, q]
    return None


# ------------------------------------------------------------------------------------------- `bench cells --fixed`, as the program does it

COUNTS = ['read_bytes_per_op', 'majfaults_per_op', 'bg_read_bytes_per_op', 'refaults_per_op', 'read_us_per_io']
AMP = ['device_bytes_per_byte', 'bytes_on_disk_per_byte', 'kept_disk_bytes_per_byte', 'held_disk_bytes_per_byte']
READ_AMP = 'device_read_bytes_per_op'
OFFER = {'beside-10k': 10000, 'beside-30k': 30000, 'beside-100k': 100000}
# cells.rs FIXED, in its order: the arm, and whether what it holds fixed is a layout.
FIXED = [('supdb-nozpages', 1), ('supdb-nocache', 1), ('supdb-cache256', 1), ('supdb-cache256tofit', 1), ('supdb-noadvice', 0),
         ('supdb-nosnap', 0), ('supdb-settle', 0)]
# The program's functions this was written from: the first ten digits of the SHA-1 of each, its white space folded.
WRITTEN_FROM = {
    'cells.rs': dict(FIXED='c257b7f44a', standing='c218ba5a21', ahead='8c1b96f925', best_fixed='70b3a94beb', each_cell='b733bcb2f6',
                     between='9760674e79', regret='071c0e3ef6', far_behind='08374093ae', render_fixed='8897b6d013', is_time='7cb67da1a9',
                     up='6c91bb5431', base='2d675d036d', diagnostic='35c44ad2f4', read_amplification='202a92cabd'),
    'figures.rs': dict(comparisons='28b45e65d1', reps_run='1a7eb85ae0', tail_holds='397da4e5d1', mark_missed='302a581c4c',
                       store_to_bound='aa6fb53082'),
    'row.rs': dict(mix_today='e33ecd7e60'), 'gate.rs': dict(higher_is_better='fe0963fc19')}


def suffix(s):
    return re.fullmatch(r'\d+t|(upd|lag)\d+pct', s) is not None


def base(q):
    h, _, t = q.rpartition('_')
    return h if h and suffix(t) else q


def is_record(q):
    """What a pass holds beside its cells: its operations, its seconds and its processor time."""
    return base(q) in ('ops', 'secs', 'cpu_us_per_op') or q in ('commits', 'reads', 'rewrites')


def is_time(q):
    return base(q) not in AMP and not q.startswith(READ_AMP)


def upward(q):
    return not q.startswith(READ_AMP) and ('per_s' in q or not re.search(r'(_us|_ms|_per_op|_per_byte|_per_io)(_|$)', q))


def comparisons(r):
    """figures.rs `comparisons`: [(workload, quantity, guarantee, {arm: {size: reps}})], reps = {s: samples, whole: the reps the arm ran,
    took: in a pass offered a rate, (whether it held it, what it made)}."""
    ms = r['measurements']
    run = {}
    for m in ms:
        if m.get('size'):
            run[m['arm'], m['size']] = max(run.get((m['arm'], m['size']), 0), len(m['samples']))
    at = {(m['workload'], m['arm'], m.get('size'), m['quantity']): m['samples'] for m in ms}
    groups, parts = {}, {}
    for m in ms:
        w, q, a, z = m['workload'], m['quantity'], m['arm'], m.get('size')
        if w == 'bound-start' or is_record(q) or a == 'floor' or not z:
            continue
        need = {'p99_us': 100, 'commit_p99_us': 100, 'p999_us': 1000, 'commit_p999_us': 1000}.get(q)
        if need:  # a tail stands on enough operations (`tail_holds`)
            over = 'commits' if q.startswith('commit_') else 'reads' if w in ('beside-rewrite', 'beside') or w in OFFER else 'ops'
            s = at.get((w, a, z, over))
            if not s or not all(n >= need for n in s):
                continue
        groups.setdefault((w, q, m['unit'], m['guarantee']), {}).setdefault(a, {})[z] = dict(s=m['samples'], whole=run[a, z], took=None)
        if base(q) in ('read_bytes_per_op', 'bg_read_bytes_per_op'):
            parts.setdefault((w, q[len(base(q)):], m['guarantee'], a, z), {})[base(q)] = (m['samples'], m['unit'])
    for (w, s, g, a, z), pair in parts.items():  # what a read took of the device, its own and the background's together
        if len(pair) == 2:
            (x, u), (y, _) = pair['read_bytes_per_op'], pair['bg_read_bytes_per_op']
            if len(x) == len(y) == run[a, z]:
                groups.setdefault((w, READ_AMP + s, u, g), {}).setdefault(a, {})[z] = dict(s=[i + j for i, j in zip(x, y)], whole=run[a, z], took=None)
    took = {}
    for (w, q, u, g), arms in groups.items():
        if w in OFFER and q == 'updates_per_s':
            for a, points in arms.items():
                for z, e in points.items():
                    took[w, g, a, z] = (all(v >= 0.95 * OFFER[w] for v in e['s']), st.median(e['s']))
    for (w, q, u, g), arms in groups.items():
        if q == 'updates_per_s':
            continue
        for (w2, g2, a, z), t in took.items():
            if (w2, g2) == (w, g):
                points = arms.setdefault(a, {})
                if z in points:
                    points[z]['took'] = t
                elif not t[0]:
                    points[z] = dict(s=[], whole=0, took=t)
        for a in [a for a in arms if not arms[a]]:
            del arms[a]
    paced = any(m['workload'] in OFFER for m in ms)
    out = []
    for (w, q, u, g), arms in sorted(groups.items()):
        b = base(q)
        if g.lower() == 'memory' and len(arms) < 2:
            continue
        if (paced and w in ('beside-rewrite', 'beside') and (is_time(q) or b == READ_AMP)) or (w in OFFER and q == 'updates_per_s'):
            continue  # a diagnostic and no cell
        if b.endswith(('_per_s', '_us', '_ms')) or b == READ_AMP or b in AMP:
            out.append((w, q, g, arms))
    return out


COMPARED = {}


def compared(p):
    if p not in COMPARED:
        COMPARED[p] = comparisons(load(p))
    return COMPARED[p]


def best_fixed(p, first_reads=False):
    """cells.rs `best_fixed`: the default's times against the best layout held fixed, which each round picks on the other rounds. Since
    ebb47759e the program counts no first read after an open; with `first_reads` it is counted, as it was when the text was written."""
    out = []
    for w, q, g, arms in compared(p):
        if 'supdb' not in arms or not is_time(q) or (q.endswith('first_read_us') and not first_reads):
            continue
        for z, mine in arms['supdb'].items():
            n = len(mine['s'])

            def whole(e):
                return (e['took'] is None or e['took'][0]) and len(e['s']) == n and e['whole'] == n and all(v > 0 for v in e['s'])

            fixed = [(a, arms[a][z]) for a, layout in FIXED if layout and z in arms.get(a, {}) and whole(arms[a][z])]
            if n < 2 or not whole(mine) or not fixed:
                continue
            up, pick = upward(q), []
            for i in range(n):
                best, high = None, None
                for a, e in fixed:
                    score = (1 if up else -1) * sum(math.log(v) for j, v in enumerate(e['s']) if j != i)
                    if high is None or score >= high:  # Rust's max_by keeps the last of equals
                        best, high = (a, e['s'][i]), score
                pick.append(best)
            f = [(x / y if up else y / x) for x, (_, y) in zip(mine['s'], pick)]
            by = {a: sum(1 for c, _ in pick if c == a) for a, _ in fixed}
            most = [a for a, _ in fixed if by[a] == max(by.values())][-1]
            out.append(dict(w=w, q=q, z=z, gm=math.exp(sum(map(math.log, f)) / n), best=most, file=p))
    return out


def between(p, other, own='supdb'):
    """cells.rs `between`, its times alone: [(workload, quantity, size, Ratio)] of the cells both arms ran in every round."""
    out = []
    for w, q, g, arms in compared(p):
        if own not in arms or other not in arms or not is_time(q) or q.endswith('first_read_us'):
            continue
        for z, mine in arms[own].items():
            e = arms[other].get(z)
            if not e or any(i['took'] and not i['took'][0] for i in (mine, e)):
                continue
            x, y = mine['s'], e['s']
            if len(x) == len(y) == mine['whole'] == e['whole'] and all(v > 0 for v in x + y):
                out.append((w, q, z, Ratio(x, y, upward(q))))
    return out


def far_behind(t):
    """cells.rs `far_behind`: lost by more than a tenth on the rounds' mean, which the program lists."""
    return t is not None and t.word == 'lost' and t.gm * 1.1 < 1


def quantile(v, q):
    v = sorted(v)
    pos = q * (len(v) - 1)
    lo, hi = math.floor(pos), math.ceil(pos)
    return v[lo] + (v[hi] - v[lo]) * (pos - lo)


def regret(src, place=None, first_reads=False):
    """(cells, the median, the 90th percentile, the cells) of how many times the best fixed layout's time the default takes."""
    c = [x for p in src.paths for x in best_fixed(p, first_reads) if src.takes(p, x['z']) and (place is None or place(p, x['z']))]
    o = [1 / x['gm'] for x in c]
    return (len(o), quantile(o, 0.5), quantile(o, 0.9), c) if o else (0, None, None, [])


# --------------------------------------------------------------------------------------------------------------------- the passages


def p_program():
    bad = []
    for f, names in WRITTEN_FROM.items():
        src = open(f'{BENCH}src/{f}').read()
        for n, want in names.items():
            rx = r'pub const FIXED: .*?\n\];\n' if n == 'FIXED' else r'\n(?:pub(?:\([a-z]+\))? )?(?:const )?fn ' + n + r'\b.*?\n}\n'
            m = re.search(rx, src, re.S)
            if not m or hashlib.sha1(re.sub(r'\s+', ' ', m.group(0)).encode()).hexdigest()[:10] != want:
                bad.append(f'{f} `{n}`' + ('' if m else ' (gone)'))
    print('the program this script copies: ' + ('every function is the one it was written from' if not bad else
          '!!! CHANGED SINCE THIS SCRIPT WAS WRITTEN, read each again before believing what is "by `bench cells --fixed`": ' + ', '.join(bad)))


def p_opening():
    said = item('', [('the full rows', r'"The full rows" are those at `([0-9a-f]{7,40})`'),
                     ('the limits', rf'at both bounds, ({NUM} and {NUM} GiB)'),
                     ('the key shapes', r'The key shapes are (consecutive numbers and random ids)')], 'The opening', r'"The full rows"')
    full = sorted(glob.glob(BENCH + 'runs/full/*.json'), key=os.path.basename)
    new = short_of(full[-1])[:7] if full else None
    fig('the full rows', said.get('the full rows'), f'{SHORT[:7]}, {len(MEMORY)} rows in bench/runs/full/; the newest there is of {new}',
        said.get('the full rows', '?')[:7] == SHORT[:7] == new, gone=not MEMORY)
    for p in MEMORY:
        a = arms_of(p)
        say(f'{rel(p)}: {KN[keys_of(p)]}, {"/".join(map(size_name, sizes_of(p)))}, {len(a)} arms, '
            + ('with' if 'supdb' in a else 'without') + ' supdb, ' + ('with' if 'faster' in a else 'without') + ' faster')
    if not MEMORY:
        say(f'MISSING: no row of {SHORT} in bench/runs/full/')
    now = {s: newest(*s) for s in STORES}
    of = sorted({short_of(p)[:7] for p in now.values() if p})
    fig('the bounded rows', 'the newest of each size and key shape', f'rows of {len(of)} commit{"s" * (len(of) != 1)}, {", ".join(of)}'
        + ('; one commit, so the sentence can name it' if len(of) == 1 else ''), all(now.values()), gone=not of)
    for (k, b, z), p in now.items():
        here = CHOSEN[k, b, z]
        say(f'{KN[k]} {size_name(z)} {bound_name(b)}: ' + (rel(p) if p else 'MISSING')
            + (f'; READ HERE FROM {", ".join(map(rel, here))}' if here[:1] != [p] else '') + (f', its other half {", ".join(map(rel, here[1:]))}' if len(here) > 1 else ''))
    words = ' and '.join(f'{x / GIB:g}' for x in sorted({bound_of(p) for p in now.values() if p})) + ' GiB'
    fig('the limits', said.get('the limits'), words, said.get('the limits') == words, gone=not of)
    shapes = {keys_of(p) for p in THESE.paths}
    fig('the key shapes', said.get('the key shapes'), ' and '.join(KN[k] for k in 'ni' if k in shapes) or 'MISSING', shapes == {'n', 'i'})


PLACES = [('in memory', lambda p, z: not bound_of(p))] + [
    (f'{size_name(z)} {bound_name(b)}', lambda p, y, b=b, z=z: bound_of(p) == b and y == z) for z in (3000000, 10000000) for b in (GIB, QUART)]


def p_layouts():
    said = item('The layouts the store picks', [('median', rf'takes ({NUM}) times the time at the median'),
                                               ('90th percentile', rf'and ({NUM}) at the 90th percentile')])
    say('by `bench cells --fixed`: how many times the best fixed layout\'s time the default takes, 1 over the geometric mean of the rounds\' factors '
        'of a cell.', '  ')
    got = {s.name: regret(s) for s in (README_N, README_I, THESE_N, THESE_I, THESE)}
    old = regret(README_N, first_reads=True)
    for key, i in (('median', 1), ('90th percentile', 2)):
        mine = '; '.join(f'{n.split(", ")[-1]} {"missing" if got[n][i] is None else two(got[n][i])}' for n in (THESE_N.name, THESE_I.name, THESE.name))
        once = lambda x: x if x is None else float(f'{x:.2f}')  # the program prints two decimals
        named = once(got[README_N.name][i])
        fig(key, said.get(key), mine, once(got[THESE_N.name][i]), (named, f'{two(named)}, its `ids:` {two(got[README_I.name][i])}'), gone=got[THESE_N.name][i] is None)
        if holds(said.get(key), named) is not True:
            say(f'over README\'s `rows:` with the first read after an open counted, as the program did before ebb47759e: {two(old[i])}'
                + (f', THE TEXT\'S FIGURE: the rows are the same and the program has come to count {old[0] - got[README_N.name][0]} cells fewer' if holds(said.get(key), once(old[i])) is True else ''))
    say('by source and by place: cells, the median, the 90th percentile, the worst cell')
    for s in (README_N, README_I, THESE_N, THESE_I, THESE):
        for place, test in [('all', None)] + PLACES:
            n, m, q, c = regret(s, test)
            if not n:
                here = any(test is None or test(p, z) for p in s.paths for z in sizes_of(p) if s.takes(p, z))
                say(f'  {s.name}, {place}: ' + ('no cell: no fixed arm stands beside the default there' if here else 'MISSING: no row'))
                continue
            w = min(c, key=lambda x: x['gm'])
            say(f'  {s.name}, {place}: {n} cells, {m:.2f}, {q:.2f}, the worst {1 / w["gm"]:.2f} ({w["w"]} {w["q"]} at {size_name(w["z"])}, {w["best"]})')
    say('"with no cell lost to a fixed layout by more than a tenth": the times lost so, by arm')
    for s, _ in FOUR:
        lost = [(t.gm, a, w, q, z, p) for p in s.paths for a, layout in FIXED if layout for w, q, z, t in between(p, a) if far_behind(t) and s.takes(p, z)]
        by = {a: sum(x[1] == a for x in lost) for a, _ in FIXED}
        say(f'  {s.name}: ' + (f'{len(lost)}: ' + (', '.join(f'{a} {n}' for a, n in by.items() if n) or 'none') if got[s.name][0] else 'MISSING'))
        for g, a, w, q, z, p in sorted(lost)[:4]:
            say(f'      {g:.2f} of {a}: {w} {q}, {KN[keys_of(p)]} {size_name(z)} {bound_name(bound_of(p))}')
    have = sorted({a for p in THESE.paths + README_N.paths for a in arms_of(p) if a.startswith('supdb')})
    kept = [a for a in have if a.startswith('supdb-z')]
    say('WORDS "beside the uncompressed records alone, never beside the compressed copy or the plain array kept from the start": supdb-nozpages '
        + ('stands' if 'supdb-nozpages' in have else 'DOES NOT STAND') + '; of supdb-zpages, supdb-zstrideforced and their kind '
        + (', '.join(kept) + ' STAND' if kept else 'none does, as the text says'))
    moves = [p for p, r in BASE.long if any(x['workload'] == 'moves' for x in r['runs'])]
    say('WORDS "Done when ... the figure of `bench long --workloads moves` is committed": '
        + (f'it is, {", ".join(map(rel, moves))}, so that clause is met' if moves else f'no such row of {SHORT}'))


KINDS = ('gets', 'scans', 'puts', 'deletes')


def phase_rates(x):
    """[(phase, operations a second)] of a run of `moves`, from one phase's start to the next's."""
    l, out = x['line'], []
    ph = l.get('phases') or []
    for i, p in enumerate(ph):
        nxt = ph[i + 1] if i + 1 < len(ph) else None
        after, end = (nxt['before'], nxt['at']) if nxt else (l['asked'], l['secs'])
        out.append((p['name'], sum(after[k] - p['before'][k] for k in KINDS) / (end - p['at'])))
    return out


def p_small_store():
    said = item('The default on a small store under a limit', [
        ('runs', r'by the medians of (\w+) runs'), ('small, before', rf'run at ({NUM}) of the rate they have with the stride form'),
        ('small, again', rf'and at ({NUM}) of it once it has shrunk again'), ('the row', r'`(bench/runs/long/[^`]+\.json)`')])
    rows = [(p, r) for p, r in BASE.long if any(x['workload'] == 'moves' for x in r['runs'])]
    if not rows:
        for key in ('the row', 'runs', 'small, before', 'small, again'):
            fig(key, said.get(key), f'MISSING: no long row of {SHORT} runs `moves`')
        return
    p, r = rows[-1]
    fig('the row', said.get('the row'), rel(p) + (f' (the last of {len(rows)})' if len(rows) > 1 else ''), said.get('the row') == rel(p))
    rate, order, killed, runs = {}, [], {}, {}
    for x in r['runs']:
        runs[x['arm']] = runs.get(x['arm'], 0) + 1
        if x.get('killed'):
            killed[x['arm']] = killed.get(x['arm'], 0) + 1
            continue
        for name, v in phase_rates(x):
            rate.setdefault((x['arm'], name), []).append(v)
            if name not in order:
                order.append(name)
    fig('runs', said.get('runs'), ', '.join(f'{a} {n}' for a, n in runs.items()) + (f'; KILLED {killed}' if killed else ''),
        COUNT.get(said.get('runs')) == runs.get('supdb'))
    held = 'supdb-zstrideforced'
    for key, name in (('small, before', 'small-reads'), ('small, again', 'small-again')):
        x, y = rate.get(('supdb', name)), rate.get((held, name))
        if not x or not y:
            fig(key, said.get(key), 'MISSING')
            continue
        t = Ratio(x, y)
        fig(key, said.get(key), f'{t.medians()} of {held} in `{name}`, a median over a median, {t.n} runs in their order', t.med)
        best = max((a for a in runs if a != 'supdb' and rate.get((a, name))), key=lambda a: st.median(rate[a, name]))
        b = Ratio(x, rate[best, name])
        say(f'the best layout held in this phase is {best}; the default is at {b.medians()} of it'
            + (', within a tenth' if b.med >= 0.9 else ', more than a tenth behind, so the item stands'))
    say('every phase: millions of operations a second, the median of the runs (the lowest-the highest), and the default over the arm')
    for name in order:
        say(f'  {name}:')
        for a in runs:
            v = rate.get((a, name))
            if not v:
                say(f'    {a}: MISSING')
                continue
            mine = rate.get(('supdb', name))
            more = '' if a == 'supdb' or not mine else f'; the default {Ratio(mine, v).medians()} of it'
            say(f'    {a}: {st.median(v) / 1e6:.3g} ({min(v) / 1e6:.3g}-{max(v) / 1e6:.3g}){more}')


def p_values():
    said = item('Rows the defaults were not chosen on', [('bytes', r'all hold (\d+)-byte values'), ('of `multi`', r'but in `multi`, (\w+) a key')])
    size = lambda ps: sorted({load(p).get('value_size', 100) for p in ps})
    mine, readme = size(THESE.paths), size(README_N.paths + README_I.paths)
    want = [int(said.get('bytes') or 0)]
    fig('bytes', said.get('bytes'), f'values of {", ".join(map(str, mine)) or "MISSING"} bytes', mine == want if mine else None,
        (readme == want, ', '.join(map(str, readme))))
    m = re.search(r'pub fn multi\(.*?Values::Each\((\d+)\)', open(BENCH + 'src/multi.rs').read(), re.S)
    fig('of `multi`', said.get('of `multi`'), f'{m.group(1) if m else "not read"}, by bench/src/multi.rs (a row does not say)',
        COUNT.get(said.get('of `multi`')) == int(m.group(1)) if m else None)
    odd = [rel(p) for p in MEMORY + OOC + [REPO + x for v in NAMED.values() for x in v if os.path.exists(REPO + x)] if load(p).get('value_size', 100) != 100]
    say('WORDS "Done when a row of 1 KB values ... is committed": rows of other values than 100 bytes, here and in bench/runs/ooc: ' + (', '.join(odd) or 'none'))


def p_first_version():
    said = item("The first version's row stops a mix", [('seconds', r'has the rate of its first (\w+) seconds')])
    if not BASE.first:
        fig('seconds', said.get('seconds'), f'MISSING: no row of {SHORT} in bench/runs/first-version/quick/')
    for p, r in BASE.first:
        x = r.get('pass_limit_secs')
        fig('seconds', said.get('seconds'), f'{x} ({rel(p)})', COUNT.get(said.get('seconds')) == x)
        cut = {}
        for c in r.get('cut') or []:
            cut.setdefault((c['arm'], c['size']), {}).setdefault(c['phase'], []).append(c['ops'] / c['count'])
        say('the mixes it stopped, by arm and size: the share of its operations each had made, the median of the reps stopped, and how many were')
        for (a, z), ph in sorted(cut.items()):
            wrap(f'{a} {size_name(z)}: ' + ', '.join(f'{k} {st.median(v):.2f} x{len(v)}' for k, v in sorted(ph.items())), '         ')
        if not cut:
            say('  none: the limit stopped nothing, so the item is spent')
    other = [rel(p) for p in THESE.paths if load(p).get('pass_limit_secs')] + [rel(p) for p, r in BASE.held if r.get('pass_limit_secs')]
    say('WORDS "The series does not": ' + ('no other row here has such a limit' if not other else f'{other} HAVE ONE'))


def p_not_run():
    item('What the suite does not run', [('deletes', r"(Only the long row of a store that moves deletes keys, and of Supdb's arms alone)"),
                                         ('threads', r'(no row has several threads commit durably at once)')])
    d = {}
    for p, r in BASE.long:
        for x in r['runs']:
            if x['line']['asked'].get('deletes'):
                d.setdefault((rel(p), x['workload']), set()).add(x['arm'])
    fig('deletes', "only the long row of the store that moves, of Supdb's arms alone",
        '; '.join(f'{f} ({w}): {", ".join(sorted(s))}' for (f, w), s in d.items()) or f'MISSING: no long row of {SHORT} deletes',
        all(w == 'moves' and all(a.startswith('supdb') for a in s) for (_, w), s in d.items()) if d else None)
    g = {}
    for r in [load(p) for p in THESE.paths] + [r for _, r in BASE.held]:
        for m in r['measurements']:
            if m['workload'].startswith('threads-'):
                g.setdefault(m['guarantee'].lower(), set()).add(m['arm'])
    fig('threads', 'no row has several threads commit durably', 'the passes of several writing threads (`threads-*`) hold '
        + ('; '.join(f'{k}: {", ".join(sorted(v))}' for k, v in sorted(g.items())) or 'no arm here: MISSING'), set(g) <= {'memory'} if g else None, gone=not g)


def p_rocksdb():
    said = item('Where the factor over RocksDB comes from', [
        ('keys', r'At (a million) keys in memory'), ('point reads', rf"run at ({NUM}) times RocksDB's rate"),
        ('over its form in memory', rf'or ({NUM}) times that of its form for a store all in memory'),
        ('mix E', rf'mix E with adjacent hot keys at ({NUM}) times'), ('the row', r'`(bench/runs/full/[^`]+\.json)`')])
    at = 1000000
    if said.get('keys') != 'a million':
        say('!!! the sentence speaks of another size than a million: the figures below are at a million, the table has every size')
    _, p = both_in('n', at, 'supdb', 'rocksdb-tuned', 'read', 'reads_per_s_1t')
    fig('the row', said.get('the row'), rel(p) if p else f'MISSING: no row of {SHORT} holds supdb beside rocksdb-tuned at 1M numbers in memory',
        said.get('the row') == rel(p) if p else None)
    for key, w, q, c in (('point reads', 'read', 'reads_per_s_1t', 'rocksdb-tuned'), ('over its form in memory', 'read', 'reads_per_s_1t', 'rocksdb-plain'),
                         ('mix E', 'mix100-E', 'ops_per_s', 'rocksdb-tuned')):
        t, _ = both_in('n', at, 'supdb', c, w, q)
        u, at_row = both_in('n', at, 'supdb', 'rocksdb-tuned-memtable', w, q) if c == 'rocksdb-tuned' else (None, None)
        stands = u and load(at_row).get('rocksdb_keeps') and not bound_of(at_row)
        fig(key, said.get(key), (f'{t.medians()} over {c} at 1M numbers, a median over a median' if t else 'MISSING')
            + (f'; {u.medians()} over rocksdb-tuned-memtable' if u else ''), t.med if t else None,
            also=[('over rocksdb-tuned-memtable, which stands for RocksDB in this row', u.med)] if stands else ())
    say('WHICH ROCKSDB: the text\'s figures are over rocksdb-tuned. Where a row in memory says `rocksdb_keeps`, the counts and README\'s table have '
        'rocksdb-tuned-memtable stand for RocksDB')
    say('  (bench/src/cells.rs, rocksdb_in) and rocksdb-tuned beside it, so "RocksDB\'s rate" is the former\'s or the sentence names the latter. `rocksdb_keeps` here: '
        + (', '.join(f'{last(p)} {load(p).get("rocksdb_keeps")}' for p in MEMORY) or 'MISSING'))
    for w, q, name in (('read', 'reads_per_s_1t', 'point reads on one thread'), ('mix100-E', 'ops_per_s', 'mix E with adjacent hot keys, 100 operations a commit')):
        say(f'{name}, in memory, medians (rounds), over rocksdb-tuned | rocksdb-tuned-memtable | rocksdb-plain')
        for k in 'ni':
            for z in ALL_SIZES:
                o = [both_in(k, z, 'supdb', c, w, q)[0] for c in ('rocksdb-tuned', 'rocksdb-tuned-memtable', 'rocksdb-plain')]
                say((f'  {size_name(z):>4} {KN[k]:<7} ' + ' | '.join(f'{t.medians() if t else "missing":<20}' for t in o)).rstrip())


def p_machine():
    said = item('A row from one dedicated machine', [
        ('models', r'virtual machines of (\w+) CPU models'), ('counters', r'with (no hardware counters)'),
        ('threads', r'no more than (\w+) reader threads'), ('stores', r'(Most of their stores in memory are smaller)'),
        ('memory', rf'specified to reach ({NUM}) times the machine'), ('keys', r'stops at (\w+ million) keys')])
    cpu = lambda r: re.sub(r'\s+', ' ', re.sub(r'\(R\)|Processor', '', r['machine'].get('cpu_model') or 'unknown')).strip()
    groups = [('in memory', [load(p) for p in MEMORY]), ('under a limit', [load(p) for p in LIMITS]), ('long', [r for _, r in BASE.long]),
              ("the first version's", [r for _, r in BASE.first]), ('held-out', [r for _, r in BASE.held])]
    some = lambda *names: sorted({cpu(r) for n, rs in groups if n in names for r in rs})
    main, longer, every = some('in memory', 'under a limit'), some('in memory', 'under a limit', 'long'), some(*[n for n, _ in groups])
    readme = sorted({cpu(load(p)) for p in README_N.paths + README_I.paths})
    n = COUNT.get(said.get('models'))
    fig('models', said.get('models'), f"{len(main)} in the full and the bounded rows, {len(longer)} with the long ones, {len(every)} with the first version's and the "
        'held-out row', n == len(main) == len(longer) if main else None, (n == len(readme), f'{len(readme)}, {", ".join(readme)}'), gone=not main)
    for name, rs in groups:
        say(f'{name}: ' + (', '.join(f'{c} x{sum(cpu(r) == c for r in rs)}' for c in sorted(set(map(cpu, rs)))) or 'MISSING'))
    rs = [r for _, rr in groups for r in rr]
    fig('counters', said.get('counters'), f'pmu_available {sorted({str(r["machine"].get("pmu_available")) for r in rs})}',
        not any(r['machine'].get('pmu_available') for r in rs) if rs else None)
    th = [int(m.group(1)) for p in THESE.paths for x in load(p)['measurements'] if x['workload'] in ('read', 'scan') for m in [re.search(r'_(\d+)t$', x['quantity'])] if m]
    fig('threads', said.get('threads'), f'{max(th) if th else "MISSING"} at most, on {sorted({r["machine"]["cpus"] for r in rs})} cores',
        COUNT.get(said.get('threads')) == max(th) if th else None, gone=not th)
    small = of = 0
    for p in MEMORY:
        l3, d = load(p)['machine'].get('l3') or 0, look(p)
        files = {(a, z): st.median(v) * z * PAIR for (a, z, w, q), v in d.items() if (w, q) == ('load', 'bytes_on_disk_per_byte')}
        small, of = small + sum(x < l3 for x in files.values()), of + len(files)
        big = sorted(f'{a} {size_name(z)} {x / 2**20:.0f}' for (a, z), x in files.items() if x >= l3)
        say(f'{last(p)}: the last-level cache is {l3 / 2**20:.0f} MiB ({cpu(load(p))}); keys and values in MiB: '
            + ', '.join(f'{size_name(z)} {z * PAIR / 2**20:.0f}' for z in sizes_of(p)) + '; files that outgrow the cache: ' + (', '.join(big) or 'none'))
    fig('stores', said.get('stores'), f'{small} of {of} stores (an arm at a size) by the bytes their files take' if of else 'MISSING', small * 2 > of and small < of if of else None)
    m = re.search(r'let need = mem_total_kb as f64 \* 1024\.0 \* ([\d.]+);', open(BENCH + 'src/run.rs').read())
    fig('memory', said.get('memory'), f'{m.group(1) if m else "not read"}, by bench/src/run.rs `full_top` (a row does not say)', float(m.group(1)) if m else None)
    top = max([z for p in MEMORY for z in sizes_of(p)], default=None)
    fig('keys', said.get('keys'), 'MISSING' if top is None else f'{size_name(top)}, {top * PAIR / 1e6:.0f} MB of keys and values on machines of '
        f'{max(load(p)["machine"]["mem_total_kb"] for p in MEMORY) / 2**20:.1f} GiB',
        None if top is None else said.get('keys') == {1000000: 'one million', 3000000: 'three million', 10000000: 'ten million'}.get(top))


def p_bound_ratio():
    said = item('The bounded figure across what it turns on', [
        ('least', rf'hold stores of ({NUM}) to {NUM} times their bound'), ('most', rf'hold stores of {NUM} to ({NUM}) times their bound'),
        ('compress', r'of values that compress by (\w+)')])
    v = [(z * (16 + load(p).get('value_size', 100)) / b, f'{size_name(z)} {KN[k]} {bound_name(b)}') for (k, b, z), ps in CHOSEN.items() for p in ps]
    if not v:
        for key in ('least', 'most', 'compress'):
            fig(key, said.get(key), 'MISSING: no bounded row')
        return
    fig('least', said.get('least'), f'{min(v)[0]:.2f} ({size_name(min(CHOSEN, key=lambda s: s[2] / s[1])[2])} {bound_name(min(CHOSEN, key=lambda s: s[2] / s[1])[1])})', min(v)[0],
        how='the bytes of the keys and values, 116 a pair, over the limit (figures.rs `store_to_bound`)')
    fig('most', said.get('most'), f'{max(v)[0]:.2f} ({size_name(max(CHOSEN, key=lambda s: s[2] / s[1])[2])} {bound_name(max(CHOSEN, key=lambda s: s[2] / s[1])[1])})', max(v)[0])
    for z, b in sorted({(z, b) for (k, b, z), ps in CHOSEN.items() if ps}):
        say(f'{size_name(z)} {bound_name(b)}: {z * PAIR / b:.3f}')
    c = sorted({load(p).get('compress', 0.5) for p in LIMITS})
    fig('compress', said.get('compress'), f'{c} of a value compresses away', c == [0.5] and said.get('compress') == 'half')


def p_thirty():
    said = item('A row of 30M keys under 1 GiB', [('largest', r'rows under a limit is of (\w+) keys')])
    top = max([z for (k, b, z), ps in CHOSEN.items() if ps], default=None)
    fig('largest', said.get('largest'), size_name(top) if top else 'MISSING', said.get('largest') == size_name(top) if top else None)
    src = open(BENCH + 'scripts/final_rows.py').read()
    say('bench/scripts/final_rows.py names limited rows of ' + (' and '.join(sorted(set(re.findall(r'"limit-[\d.]+gib-(\w+)"', src)), key=len)) or '(not read)') + ' keys')


def p_kills():
    said = item('RocksDB under a small limit, on one heap', [('limit', r'uniform updates under (\d+ MiB)'), ('kills', r'holds (\w+) kills of RocksDB')])
    want = [(p, r) for p, r in BASE.long if limit_of(r) and any(x['workload'] == 'updates-uniform' for x in r['runs'])]
    if not want:
        for key in ('limit', 'kills'):
            fig(key, said.get(key), f'MISSING: no long row of {SHORT} of uniform updates under a limit')
    for p, r in want:
        fig('limit', said.get('limit'), f'{limit_of(r) / 2**20:g} MiB ({rel(p)})', said.get('limit') == f'{limit_of(r) / 2**20:g} MiB')
        of = [x for x in r['runs'] if x['arm'].startswith('rocksdb')]
        k = [x for x in of if x.get('killed')]
        fig('kills', said.get('kills'), f'{len(k)} of {len(of)} runs of {", ".join(sorted({x["arm"] for x in of}))}'
            + (f', after {", ".join(f"{x.get("killed_after") or 0:.0f}" for x in k)} s' if k else ''), COUNT.get(said.get('kills')) == len(k))
    say('every long row: the runs its limit killed, by arm')
    for p, r in BASE.long:
        k = {}
        for x in r['runs']:
            if x.get('killed'):
                k[x['arm']] = k.get(x['arm'], 0) + 1
        say(f'  {last(p)}: {r["runs"][0]["workload"]}, {f"{limit_of(r) / 2**20:g} MiB" if limit_of(r) else "no limit"}: {k or "none"}')


def p_presence():
    """Items that say what a row holds."""
    q = {(m['workload'], m['quantity']) for p in MEMORY for m in load(p)['measurements']}
    said = item("The shuffled load's bytes on disk", [('read after', r'Bytes on disk are read after (the ordered load alone)')])
    for w in ('load', 'load-shuffled'):
        say(f'{w}: ' + ', '.join(f'{x} {"held" if (w, x) in q else "NOT held"}' for x in ('device_bytes_per_byte', 'bytes_on_disk_per_byte')))
    a, b = ('load', 'bytes_on_disk_per_byte') in q, ('load-shuffled', 'bytes_on_disk_per_byte') in q
    fig('read after', said.get('read after'), 'MISSING' if not q else f'after the ordered load {"yes" if a else "no"}, after the shuffled {"yes" if b else "no"}', a and not b if q else None)
    said = item('Latency past one quantity', [('quantities', r'carry (the p50, p99 and p99\.9 of a read and the p99 and p99\.9 of a commit) beside a rewrite')])
    have = [x for x in ('p50_us', 'p99_us', 'p999_us', 'commit_p99_us', 'commit_p999_us') if ('beside-rewrite', x) in q]
    fig('quantities', said.get('quantities'), 'beside-rewrite: ' + (', '.join(have) or 'MISSING'), len(have) == 5, gone=not have)
    item("FASTER's group in the full row", [('against', r'(read against the quick rows)')])
    say('no figure. Rows that hold `faster`: in memory ' + (', '.join(last(p) for p in MEMORY if 'faster' in arms_of(p)) or 'none') + '; quick '
        + (', '.join(last(p) for p, r in BASE.held if any(m['arm'] == 'faster' for m in r['measurements'])) or 'none'))


def burst_secs(k, b, z, share):
    """How long the default's burst to a share of the keys took, in seconds, a round each: (the samples, how). A row without the clock of the
    burst has its rate, and the three bursts write 1, 9 and 90 keys in a hundred: a point's share counts the bursts before it."""
    for of in ('upd', 'lag'):
        v = samples(k, b, z, 'supdb', 'lag-burst', f'secs_{of}{share}pct')
        if v:
            return v, ''
    for of in ('upd', 'lag'):
        v = samples(k, b, z, 'supdb', 'scan-lag', f'updates_per_s_{of}{share}pct')
        if v:
            return [{1: 0.01, 10: 0.09, 100: 0.9}[share] * z / x for x in v if x], '~'
    return [], ''


def p_short_cells():
    said = item('A burst and a cold round that ride out one stall', [('shorter', r'(Both are shorter) than the')])
    say('milliseconds of the default\'s bursts to 1, 10 and 100 in a hundred of the keys, which write 1, 9 and 90 (~ by the burst\'s rate), and of its cold rounds '
        'together; the minimum pass is 100 ms (run.rs MIN_PASS_SECS)')
    out, cold, n = [], [], {0: 0, 1: 0}
    for k in 'ni':
        for b, z in [(0, z) for z in ALL_SIZES] + [(b, z) for b in (GIB, QUART) for z in (3000000, 10000000)]:
            o = []
            for share in (1, 10, 100):
                v, how = burst_secs(k, b, z, share)
                o.append('missing' if not v else f'{how}{1e3 * st.median(v):.3g}')
                n[bool(b)] += bool(v)
                if v and st.median(v) >= 0.1:
                    out.append((bool(b), f'{share}% at {size_name(z)} {KN[k]}{" " + bound_name(b) if b else ""}'))
            c = samples(k, b, z, 'supdb', 'read-cold', 'secs')
            cold += [st.median(c)] if c else []
            say(f'  {size_name(z):>4} {KN[k]:<7} {bound_name(b)}{tag(CHOSEN[k, b, z][0]) if b and CHOSEN.get((k, b, z)) else ""}: bursts {" / ".join(o)}'
                + ('' if b and not c else f'; cold {"missing" if not c else f"{1e3 * st.median(c):.3g}"}'))
    longer = lambda b: [w for c, w in out if c == b]
    told = lambda b: f'{n[b] - len(longer(b))} of {n[b]} bursts are' + (f', and not {", ".join(longer(b))}' if longer(b) else '') if n[b] else 'the bursts are missing'
    fig('shorter', said.get('shorter'), f'in memory {told(0)}; {f"{sum(x < 0.1 for x in cold)} of {len(cold)} cold cells are" if cold else "the cold cells are missing"}; under a limit {told(1)}',
        not out and all(x < 0.1 for x in cold), gone=not any(n.values()))


SHARES = ((1, 'one'), (10, 'ten'), (100, 'a hundred'))


def burst(p, z, share):
    return pair_in(p, z, 'supdb', 'supdb-nocache', 'scan-lag', (f'updates_per_s_upd{share}pct', f'updates_per_s_lag{share}pct'))


def p_burst():
    said = item('A burst of updates pays for the block cache', [
        ('from', r'From (\w+ \w+ thousand) keys up in memory'),
        ('in memory, least', rf'run at ({NUM}) to {NUM} of `supdb-nocache`'), ('in memory, most', rf'run at {NUM} to ({NUM}) of `supdb-nocache`'),
        ('the exception', r'but for the (one-percent burst at three hundred thousand)'),
        ('under a limit, least', rf'under a bound at ({NUM}) to {NUM} in'), ('under a limit, most', rf'under a bound at {NUM} to ({NUM}) in'),
        ('cells', r'in (\w+ cells of \w+)')])
    say('by `bench cells --fixed`: scan-lag updates_per_s, supdb over supdb-nocache, the geometric mean of the rounds. A range is of the cells lost by '
        'more than a tenth, which the program lists, from 300K in memory and at 3M under a limit.', '  ')
    arms = ('supdb', 'supdb-nocache')

    def span(src, k, sizes, limits):
        """Of a source's bursts: the least and the most of those lost by more than a tenth, how many are, of how many, and the others."""
        have = [((b, z, n), burst(src.row(k, b, z, arms), z, n)) for b in limits for z in sizes for n, _ in SHARES]
        have = [(c, t) for c, t in have if t]
        lost = [t.gm for c, t in have if far_behind(t)]
        return (min(lost, default=None), max(lost, default=None), len(lost), len(have), [(c, t) for c, t in have if not far_behind(t)])

    def others(rest):
        return ', '.join(f'{n}% at {size_name(z)}{" " + bound_name(b) if b else ""} {t.gm:.2f} ({t.word})' for (b, z, n), t in rest) or 'none'

    R = {s.name: (span(s, k, (300000, 1000000, 3000000), (0,)), span(s, k, (3000000,), (GIB, QUART))) for s, k in FOUR}
    mine, other, readme = R[THESE_N.name], R[THESE_I.name], R[README_N.name]
    edge = lambda r, j: 'missing' if not r[3] else 'none lost' if r[j] is None else two(r[j])
    for i, where in enumerate(('in memory', 'under a limit')):
        for j, side in enumerate(('least', 'most')):
            key = f'{where}, {side}'
            fig(key, said.get(key), f'numbers {edge(mine[i], j)}, ids {edge(other[i], j)}', False if mine[i][j] is None else mine[i][j],
                (readme[i][j], f'{edge(readme[i], j)}, its `ids:` {edge(R[README_I.name][i], j)}'), gone=not mine[i][3])
    word = {v: k for k, v in COUNT.items()}
    count = lambda r: f'{word.get(r[1][2])} cells of {word.get(r[1][3])}'
    tally = lambda r: f'{r[2]} of {r[3]}' if r[3] else 'missing'
    fig('cells', said.get('cells'), f'numbers {tally(mine[1])}, ids {tally(other[1])}', said.get('cells') == count(mine),
        (said.get('cells') == count(readme), tally(readme[1])), gone=not mine[1][3])
    def since(src, k):
        """How many of the three bursts are lost by more than a tenth at each size in memory, and the size from which two or more are at every size."""
        n = {}
        for z in ALL_SIZES:
            ts = [t for t in (burst(src.row(k, 0, z, arms), z, x) for x, _ in SHARES) if t]
            if ts:
                n[z] = sum(far_behind(t) for t in ts)
        z0 = next((z for z in sorted(n) if all(n[y] >= 2 for y in n if y >= z)), None)
        return z0, ', '.join(f'{size_name(z)} {x}' for z, x in n.items())
    f_n, f_i, f_r = since(THESE_N, 'n'), since(THESE_I, 'i'), since(README_N, 'n')
    names = {30000: 'thirty thousand', 100000: 'a hundred thousand', 300000: 'three hundred thousand', 1000000: 'a million', 3000000: 'three million'}
    show = lambda f: f'{size_name(f[0]) if f[0] else "no size"} (bursts of three lost by more than a tenth: {f[1]})' if f[1] else 'missing'
    fig('from', said.get('from'), f'numbers {show(f_n)}; ids {show(f_i)}', names.get(f_n[0]) == said.get('from'),
        (names.get(f_r[0]) == said.get('from'), show(f_r)), 'The size from which two or more of the three bursts are lost by more than a tenth at every size.', gone=not f_n[1])
    only = lambda r: [c for c, _ in r[0][4]] == [(0, 300000, 1)]
    left = lambda r: others(r[0][4]) if r[0][3] else 'missing'
    fig('the exception', said.get('the exception'), 'not lost by more than a tenth from 300K in memory: numbers ' + left(mine) + '; ids ' + left(other),
        only(mine), (only(readme), left(readme)), gone=not mine[0][3])
    told = lambda r: f'{r[2]} of {r[3]} are lost by more than a tenth' + (f', {two(r[0])} to {two(r[1])}' if r[2] else '') if r[3] else 'MISSING'
    for name, r in R.items():
        for i, where in enumerate(('in memory from 300K', 'under a limit at 3M')):
            say(f'{name if not i else " " * len(name)}{" " if i else ":"} {where} {told(r[i])}' + (f'; the others: {others(r[i][4])}' if r[i][3] else ''))
    for where, i in (('in memory from 300K', 0), ('under a limit at 3M', 1)):
        m = [R[s.name][i] for s in (THESE_N, THESE_I)]
        lo, hi = [x[0] for x in m if x[0]], [x[1] for x in m if x[1]]
        say(f'these rows, both: {where} ' + told((min(lo, default=None), max(hi, default=None), sum(x[2] for x in m), sum(x[3] for x in m))))
    say('every cell, the bursts of 1 | 10 | 100 in a hundred of the keys:')
    for s, k in FOUR:
        for b, sizes in ((0, ALL_SIZES), (GIB, (3000000, 10000000)), (QUART, (3000000, 10000000))):
            for z in sizes:
                p = s.row(k, b, z, arms)
                o = [burst(p, z, n) for n, _ in SHARES]
                if p or s.mine or b:
                    say(f'  {s.name}, {size_name(z)} {bound_name(b)}: ' + ((' | '.join(t.rounds() if t else 'missing' for t in o) + f' [{short_of(p)[:7]}]') if p else 'MISSING'))
    say('TRAP: rows before 57feb118e draw a burst\'s keys with repeats (`_lag1pct`) and the newer ones write each key once (`_upd1pct`; bench/DESIGN.md, '
        '"Lag, snapshots and tails"): the two are cells of their own, so a move between')
    say('  README\'s rows and the new ones is no trend.')


def p_buffered_burst():
    said = item("The buffered arm's first burst", [('long', r'The cell is (a millisecond) long')])
    o = {a: {KN[k]: [1e3 * x for x in samples(k, 0, 100000, a, 'lag-burst', 'secs_upd1pct') or []] for k in 'ni'} for a in ('supdb-ingest', 'supdb-nosync')}
    text = lambda a: '; '.join(f'{k} ' + (f'{st.median(v):.2f} ms ({min(v):.2f}-{max(v):.2f})' if v else 'missing') for k, v in o[a].items())
    mine = [v for v in o['supdb-ingest'].values() if v]
    fig('long', said.get('long'), text('supdb-ingest') + ' (supdb-ingest at 100K in memory, lag-burst secs_upd1pct)', all(0.5 <= st.median(v) < 1.5 for v in mine), gone=not mine)
    say('supdb-ingest is the arm the item named at 7e479bd4b; supdb-nosync, the buffered arm of the counts, beside it: ' + text('supdb-nosync'))


def p_unsealed():
    said = item('Scans on a store with unsealed keys spread', [('slower', r'off the bulk walk, (a fifth to a quarter) slower')])
    say('No source is named. The rows hold the item\'s own test, which its earlier wordings named: the default\'s threaded scans after the mixes (`scan-mixed`) '
        'over its scans of the store as loaded (`scan`).', '  ')
    xs = {}
    for k in 'ni':
        for b, sizes in ((0, ALL_SIZES), (GIB, (3000000, 10000000)), (QUART, (3000000, 10000000))):
            for z in sizes:
                o = []
                for t in (2, 3):
                    x, y = (samples(k, b, z, 'supdb', w, f'entries_per_s_{t}t') for w in ('scan-mixed', 'scan'))
                    if x and y:
                        r = Ratio(x, y)
                        xs[k, b, z, t] = r.med
                        o.append(f'{t} threads {r.medians()}')
                    else:
                        o.append(f'{t} threads missing')
                say(f'  {size_name(z):>4} {KN[k]:<7} {bound_name(b)}{tag(CHOSEN[k, b, z][0]) if b and CHOSEN.get((k, b, z)) else ""}: ' + ', '.join(o))
    part = lambda k: [x for (j, b, z, t), x in xs.items() if j == k and not b]
    fig('slower', said.get('slower'), '; '.join(f'in memory over {KN[k]} {min(part(k)):.2f} to {max(part(k)):.2f} of the rate' for k in 'ni' if part(k)) or 'MISSING')


def p_ordered_load():
    said = item("A bounded ordered load's commits wait", [
        ('keys', r'At (ten million) keys'), ('p99 commit', r"p99 commit is (about \w+) `supdb-nozpages`"), ('rate', rf'and its rate ({NUM})')])
    say('supdb over supdb-nozpages by the geometric mean of the rounds: the rate as a share, the p99 commit as how many times as long.', '  ')
    arms = ('supdb', 'supdb-nozpages')
    at = lambda s, k, b, w='load', z=10000000: (s.row(k, b, z, arms), pair_in(s.row(k, b, z, arms), z, *arms, w, ('ops_per_s',)),
                                                pair_in(s.row(k, b, z, arms), z, *arms, w, ('commit_p99_us',)))
    some = lambda s, k, i: [at(s, k, b)[i] for b in (GIB, QUART)]
    text = lambda ts: ' and '.join(two(t.gm) if t else 'missing' for t in ts)
    for key, i in (('p99 commit', 2), ('rate', 1)):
        def ok(ts):
            xs = [t.gm for t in ts if t]
            if not xs:
                return None
            r = all(1.75 <= x < 2.25 for x in xs) if i == 2 else all(abs(x - float(said.get(key) or 0)) < 0.015 for x in xs)
            return 'AS IN THE TEXT UNDER ONE BOUND, THE OTHER MISSING' if r and len(xs) < len(ts) else r
        mine, other, readme = some(THESE_N, 'n', i), some(THESE_I, 'i', i), some(README_N, 'n', i)
        fig(key, said.get(key), f'at 10M numbers {text(mine)}, ids {text(other)} (under 1 and 1.25 GiB)', ok(mine), (ok(readme), text(readme)), gone=not any(mine),
            also=[('over ids', ok(other))])
    say('The sentence names no kind of key and says "under either bound", so it is held to ids as to numbers. About twice is 1.75 to 2.25 here, and the rate within 0.015.')
    say('every cell; 3M, which the sentence does not speak of, stands beside 10M:')
    for s, k in FOUR:
        for z in (10000000, 3000000):
            for b in (GIB, QUART):
                p = s.row(k, b, z, arms)
                say(f'  {s.name}, {size_name(z)} {bound_name(b)}: ' + (f'[{short_of(p)[:7]}]' if p else 'MISSING'))
                for w in ('load', 'load-put', 'load-shuffled') if p else ():
                    _, r, c = at(s, k, b, w, z)
                    if r or w != 'load-put':
                        say(f'      {w}: rate ' + (r.rounds() if r else 'missing') + '; p99 commit ' + (c.rounds(False) + ' times as long' if c else 'missing'))
    say('*The ordered load beside the builds ahead* (Performance in memory) gives the same two arms at 10M ids under 1 GiB from a pairing of its own, at 6755bf0a7: read the two together.')


MIXES = [f'{f}-{x}' for f in ('mix100', 'mix100s') for x in 'ABCDEF']
CACHES = ('supdb-nocache', 'supdb-cache256tofit')


def p_mixes():
    said = item('The default trails a fixed cache in the mixes', [
        ('mixes', r'Where the mixes (A, B, D and F), which'), ('1.25 GiB, least', rf'they read ({NUM}) to {NUM} of it under 1\.25 GiB'),
        ('1.25 GiB, most', rf'they read {NUM} to ({NUM}) of it under 1\.25 GiB'), ('1 GiB', rf'and ({NUM}) under 1 GiB')])
    say('by `bench cells --fixed`: ops_per_s of mix100 (adjacent hot keys) and mix100s (scrambled), a hundred operations a commit, supdb over supdb-nocache and '
        'supdb-cache256tofit, at 3M and 10M, the', '  ')
    say('geometric mean of the rounds. "Lost" is lost by more than a tenth, which the program lists.', '  ')
    R = {(s.name, b): sorted(((t.gm, w, z, c, t, p) for p in s.paths if bound_of(p) == b for c in CACHES for w, q, z, t in between(p, c)
                              if w in MIXES and q == 'ops_per_s' and s.takes(p, z)), key=lambda x: x[0]) for s, _ in FOUR for b in (GIB, QUART)}
    lost = lambda cs, letters: [x for x in cs if far_behind(x[4]) and x[1][-1] in letters]
    edge = lambda s, b: (lambda l: (l[0][0], l[-1][0]) if l else (None, None))(lost(R[s.name, b], 'ABDF'))
    def mark(s, b, *sides):
        """The least or the most of the cells lost, or both, or why there is none."""
        return 'missing' if not R[s.name, b] else 'none lost' if None in edge(s, b) else ' to '.join(two(edge(s, b)[j]) for j in sides)
    text = lambda key: float(said.get(key) or 0)
    for key, b, j in (('1.25 GiB, least', QUART, 0), ('1.25 GiB, most', QUART, 1)):
        x, i = edge(THESE_N, b)[j], edge(THESE_I, b)[j]
        inside = None if not R[THESE_I.name, b] else (i is None or (i >= text(key) - 0.005 if not j else i <= text(key) + 0.005)) and "INSIDE THE TEXT'S RANGE"
        fig(key, said.get(key), f'numbers {mark(THESE_N, b, j)}, ids {mark(THESE_I, b, j)}', False if x is None else x,
            (edge(README_N, b)[j], f'{mark(README_N, b, j)}, its `ids:` {mark(README_I, b, j)}'), gone=not R[THESE_N.name, b], also=[('over ids', inside)])

    def near(s):
        """The one figure the text has for a range: both ends of it rounded as the text rounds, or both within a hundredth and a half."""
        if not R[s.name, GIB]:
            return None
        ends = edge(s, GIB)
        if None in ends or any(abs(x - text('1 GiB')) >= 0.015 for x in ends):
            return False
        return all(holds(said.get('1 GiB'), x) is True for x in ends) or f'WITHIN A HUNDREDTH AND A HALF: it is {mark(s, GIB, 0, 1)}'
    fig('1 GiB', said.get('1 GiB'), f'numbers {mark(THESE_N, GIB, 0, 1)}, ids {mark(THESE_I, GIB, 0, 1)}', near(THESE_N),
        (near(README_N), f'{mark(README_N, GIB, 0, 1)}, its `ids:` {mark(README_I, GIB, 0, 1)}'), gone=not R[THESE_N.name, GIB], also=[('over ids', near(THESE_I))])
    say('The sentence names no kind of key, so it is held to ids as to numbers.')
    got = {s.name: ''.join(sorted({x[1][-1] for b in (GIB, QUART) for x in lost(R[s.name, b], 'ABCDEF')})) for s, _ in FOUR}
    fig('mixes', said.get('mixes'), f'lost over numbers {", ".join(got[THESE_N.name]) or "none"}; over ids {", ".join(got[THESE_I.name]) or "none"}',
        set(got[THESE_N.name]) - set('CE') == set('ABDF'), (set(got[README_N.name]) - set('CE') == set('ABDF'), ', '.join(got[README_N.name])),
        'C reads alone and E scans: the sentence leaves both out.', gone=not any(R[THESE_N.name, b] for b in (GIB, QUART)))
    say('the cells lost by more than a tenth:')
    for s, _ in FOUR:
        for b in (GIB, QUART):
            cs = R[s.name, b]
            say(f'  {s.name} {bound_name(b)}: ' + (f'{len(lost(cs, "ABDF"))} of {sum(x[1][-1] in "ABDF" for x in cs)} of A, B, D and F, {len(lost(cs, "CE"))} of '
                f'{sum(x[1][-1] in "CE" for x in cs)} of C and E' if cs else 'MISSING'))
            for g, w, z, c, t, p in lost(cs, 'ABCDEF'):
                say(f'      {size_name(z)} {w} over {c}: {t.rounds(False)} [{short_of(p)[:7]}]')
    say('every mix, the rounds\' mean over supdb-nocache | supdb-cache256tofit:')
    for s, k in FOUR:
        for z in (3000000, 10000000):
            for b in (GIB, QUART):
                p = s.row(k, b, z, ('supdb',) + CACHES)
                o = [f'{w[3:]} ' + '|'.join(two(t.gm) if t else 'missing' for t in (pair_in(p, z, 'supdb', c, w, ('ops_per_s',)) for c in CACHES)) for w in MIXES] if p else []
                wrap(f'{s.name}, {size_name(z)} {bound_name(b)}: ' + (', '.join(o) + f' [{short_of(p)[:7]}]' if p else 'MISSING'), '         ')


def p_rewrite_reps():
    said = item("The full rewrite's burst at three million keys under 1 GiB", [('reps', r'takes the (faults of its fast reps in every rep)')])
    say('No figure; the words are answered a round at a time. What the upkeep thread reads from the device for an update, and the seconds of the burst of every key:', '  ')
    at = {}
    for k in 'ni':
        for b in (GIB, QUART):
            o = []
            for a in ('supdb', 'supdb-nocache', 'supdb-nozpages'):
                x, y = (samples(k, b, 3000000, a, 'lag-burst', f'{q}_upd100pct') for q in ('bg_read_bytes_per_op', 'secs'))
                if x and a == 'supdb':
                    at[k, b] = x
                o.append(f'{a} ' + (' '.join(f'{v:.0f}' for v in x) + ' bytes' + (f', {" ".join(f"{v:.1f}" for v in y)} s' if y else '') if x else 'missing'))
            p = (CHOSEN.get((k, b, 3000000)) or [None])[0]
            say(f'  {KN[k]} {bound_name(b)}{tag(p)}: ' + '; '.join(o))
    fig('reps', said.get('reps'), ', '.join(f'{KN[k]} ' + (' / '.join(f'{v:.0f}' for v in at[k, GIB]) if (k, GIB) in at else 'missing') for k in 'ni')
        + ' bytes read for an update, by round, under 1 GiB', gone=not any((k, GIB) in at for k in 'ni'))


def p_cold():
    said = item("The cold reads' premise beside a busy machine", [('share', r'which happens in (a tenth of cells) on a busy machine')])
    for name, ps in (('these rows', MEMORY + LIMITS), ('the rows README names', README_N.paths + README_I.paths)):
        none = 0
        for p in ps:
            r = load(p)
            cells = {(m['arm'], m.get('size')) for m in r['measurements'] if m['workload'] == 'read-cold'}
            c = r.get('cold_refused') or []
            none += bool(cells) and not c
            if c:
                say(f'{name}: {last(p)}: {len(c)} passes refused, in {len({(x["arm"], x["size"]) for x in c})} of {len(cells)} cells')
        say(f'{name}: {none} rows with cold reads and none refused')
    fig('share', said.get('share'), 'no answer: a row does not say that its machine was busy (a count of its own, beside four spinning loops)')


def p_absent():
    said = item('An absent key in the smallest store', [
        ('Supdb', rf'a read of one takes ({NUM}) ns'), ('the first version', rf'ns against the ({NUM}) of the'),
        ('from 30,000', r'which is (behind or level) from 30,000'), ('a key that is there', r'takes (ten times) as long over a key that is there')])
    say('The text stands on a command of its own, `bench run --top 10000` at 2e3f4535d. The first version\'s row holds both arms in one run over consecutive', '  ')
    say('numbers, so it answers the same. A nanosecond is the machine\'s: what is to be read across machines is how many times the first version\'s time Supdb takes.', '  ')
    got, row = {}, BASE.first[-1:]
    for w in ('read-absent', 'read') if row else ():
        for z in ALL_SIZES[:4]:
            x, y = ((look(row[0][0]).get((a, z, w, 'reads_per_s_1t')) for a in ('supdb', 'supdb-v0')))
            if x and y:
                got[w, z] = 1e9 / st.median(x), 1e9 / st.median(y), Ratio(y, x)  # the time of Supdb over the first version's
    none = None, None, None
    x, y, t = got.get(('read-absent', 10000), none)
    fig('Supdb', said.get('Supdb'), f'{x:.1f} ns at 10K ({last(row[0][0])})' if t else 'MISSING', x)
    fig('the first version', said.get('the first version'), f'{y:.1f} ns at 10K' if t else 'MISSING', y)
    said_ratio = float(said.get('Supdb') or 0) / float(said.get('the first version') or 1)
    say(f'so Supdb takes {t.medians() if t else "MISSING"} times its time, where the text\'s two figures make {said_ratio:.2f}')
    past = {z: got['read-absent', z][2] for z in ALL_SIZES[1:4] if ('read-absent', z) in got}
    fig('from 30,000', said.get('from 30,000'), 'Supdb takes ' + (', '.join(f'{size_name(z)} {u.med:.2f}' for z, u in past.items()) or 'MISSING') + ' of its time',
        all(u.med <= 1.03 for u in past.values()) if past else None, gone=not past)
    x, y, t = got.get(('read', 10000), none)
    fig('a key that is there', said.get('a key that is there'), f'{y / x:.1f} times Supdb\'s time at 10K' if t else 'MISSING', 9 <= y / x < 11.5 if t else None)
    for (w, z), (x, y, t) in got.items():
        say(f'  {w} at {size_name(z)}: supdb {x:.1f} ns, supdb-v0 {y:.1f} ns; Supdb takes {t.medians()} times its time')


def p_chores():
    said = item("The ARM Linux runners' class names no CPU", [('unknown', r'Their rows read `(\w+)`')])
    bad = []
    for p in sorted(glob.glob(BENCH + 'runs/*/*.json') + glob.glob(BENCH + 'runs/first-version/quick/*.json')):
        m = re.search(r'"arch":\s*"([^"]*)".*?"cpu_model":\s*"([^"]*)"', open(p).read(6000), re.S)
        if m and m.group(2).lower() in ('unknown', ''):
            bad.append((last(p), m.group(1)))
    fig('unknown', said.get('unknown'), f'{len(bad)} committed rows of an unknown CPU, of {", ".join(sorted({a for _, a in bad})) or "none"}', bool(bad))
    wrap(', '.join(p for p, _ in bad) or 'none', '         ')
    said = item('The scales are named for their size', [('quick', r'`bench run --scale quick` takes (more than an hour)')])
    o = [(sum(x for m in r['measurements'] if base(m['quantity']) == 'secs' for x in m['samples'] if x), p) for p, r in BASE.held + BASE.first]
    fig('quick', said.get('quick'), 'the clocked passes alone take ' + ('; '.join(f'{t / 3600:.2f} h ({last(p)}{", with the first version" if "first-version" in p else ""})' for t, p in o) or 'MISSING'),
        all(t > 3600 for t, _ in o) if o else None, gone=not o)
    item('A release of the measured commit', [('tag', r'(No tag names the commits)')])
    tags = {}
    for s in sorted({short_of(p)[:7] for p in README_N.paths + README_I.paths} | {SHORT[:7]} | {short_of(p)[:7] for p in ASKED + LIMITS}):
        try:
            tags[s] = subprocess.run(['git', '-C', REPO, 'tag', '--points-at', s], capture_output=True, text=True, timeout=20).stdout.split()
        except Exception as e:
            say(f'{s}: not asked ({e})')
    fig('tag', 'no tag names the commits the rows were taken at', ', '.join(f'{s} {" ".join(t) or "no tag"}' for s, t in tags.items()), not any(tags.values()))


# What the text below the first "### Evidence" says in figures that no row answers: how a title begins, and where its figures are from.
OWN = {
    'The bounded figure across': 'killed at ten times the bound: `ooc.sh 348127232` at f4ea9119',
    'A row of 30M keys under 1 GiB': 'five hours, 2 h 54 min, 21.3M of 30M, 2,700 a second, 17.5 GB: `ooc.sh 1073741824 --bottom 30000000` at 14b280ceb',
    "The cold reads' premise": 'a tenth of cells: cold-count.sh beside four spinning loops (ROADMAP.md at d01d0aa40 has the command)',
    'The first read after an ordered recovery': '0.6 us of 4: a pairing with 80ca119 by alternate.py (its command stood in ROADMAP.md at 7e479bd4b)',
    "The buffered arm's first burst": '0.95x: two `ci` runs against an earlier engine (ROADMAP.md at 7e479bd4b names them)',
    "A plan's look for ranges": 'half a second a plan: no source named',
    'A second flush a commit': 'two flushes a commit: `bench ab` and strace at b5b2d8000',
    "The upkeep thread's alertness": 'a sixth: no source named, nor in ROADMAP.md at 7e479bd4b',
    'Scans on a store with unsealed keys spread': 'a fifth to a quarter: no source named; the cells above are the nearest the rows hold',
    'The ordered load beside the builds ahead': '0.78x to 0.99x, 1.05x to 1.54x, 0.81x to 1.04x: `bench ab` at 6755bf0a7, over ids',
    "A build's flush left": '146 MB, a tenth of a second: bench/EVIDENCE.md',
    'A scan pass that reads at a third': 'three reps of sixty: `bench ab` over twenty sittings (ROADMAP.md at 7e479bd4b has the command)',
    "The shared table's in-place update": '4-5%, 24 instructions: release/findings/unsafe.md at 07dec03b',
    'A scan every few hundred commits': 'half to four fifths, under a half: a probe in one sitting, not named',
    'The default trails a fixed cache in the mixes': 'under 256 MiB, 0.54 to 0.66, 1.9 to 2.5, 0.70 to 0.81, 1.48: `ooc.sh 268435456` at 4b7543413',
    'The full rewrite of a store ten times': 'ten times the CPU: no source named',
    'A commit waits for a whole merge': '37 commits over 400 ms, 1.2 s: `pace_probe` at 9aa391dae',
    "The bounded rewrite's pace": 'two and a half times: no command; the trial is at fd6b28137',
    'A burst of one percent under a bound': 'a third, an eighth, a quarter: against 0.1.0, by handover/rows2/msg010.py (its part `bounded`), in no row of bench/runs',
    'A kill beside a rewrite': 'one in twenty-eight and the rest: `ooc.sh 268435456` at bfec7abd5, `beside_scans` at 7762c564f and d6f4368b',
    'Commits of whole seconds beside': '`beside_scans` at f41445e5b, 7762c564f, d6f4368b and others',
    "A handle's first scan behind a writer": '5 settles over 100 ms: a program not in the tree, at 7f5797def',
    'The commit that freezes a table': '65 to 137 ms, one in 2,200: no source named',
    'A writer waits while the allocator': '87 to 306 ms, 7 of 8.6 million: at 4b7543413 and bab8981e4',
    'Scans beside a writer that never pauses': '44% and 8%: one run a side, no source named',
    "The writer's wait for its upkeep": '30 to 65 ms, 255 ms: no source named',
    "A block's build asks the kernel": 'seven looks, 6%: at b9eddd396, a program not in the tree',
    'The ordered load under a cipher': 'trails at small sizes: the encrypted quick row at cc1af6a, which is not in the tree',
    'The loads with the controller on under a cipher': '0.79-0.92x: pair.sh supdb-cipherauto supdb-cipher at 9b5c4f5 (ROADMAP.md at 7e479bd4b)',
    'The lag sweep with the controller on': 'up to five times: the same pairing at 9b5c4f5',
    'The open after a crash, under a cipher': '2.6 times: the encrypted quick row at cc1af6a, which is not in the tree',
    'The encrypted roster past the quick scale': 'its row is not in the tree: no committed row holds `supdb-cipher`',
    "The controller's model held to a measurement": '0.6 a read: no source named',
    'A chunk of plaintext on a page': '167,000 to 149,000 a second: `cipher_store` at d426a23f7 and be772d29e',
    'A commit of an encrypted load': '`beside_scans ... cipher` at 4b7543413',
    'The merges behind an encrypted load': '`beside_scans ... cipher short` at 4b7543413',
    'An absent key in the smallest store': '55 ns against 40: `bench run --top 10000` at 2e3f4535d; the first version\'s row answers it too, above',
    'A scan over a block whose every key': '3 to 11 in a hundred: `pair.yml` at 722b787cd',
    "The settle's cost a key": "E's commit at twice LMDB's: no source named; no row holds a mix's commits apart, and the section the item points to has no such figure",
    "A write's first touch of the memtable": 'an eighth: `perf record` at 26315ea (ROADMAP.md at 7e479bd4b)',
    "`supdb-ingest`'s read p99": '6%: `ci` runs against 80ca119 (ROADMAP.md at 7e479bd4b)',
    "The wakes of a segment's helper": '17 to 29 of 600, 2.6 to 10.4%: `pair.yml`',
    "Where a partition's first value lies": '`place_sweep` at 57164504807a',
    'A settle with nothing to settle': '0.07, 0.9 and 2.6 ms: at a7e3696de',
    'A commit to a key of many small values': 'at a7e3696de',
    "A fault's own CPU in its price": '17 us where the read costs 2: no source named ("no row of the suite has been read for it")',
    'The free lists count against a stated memory': '250 MiB for 128, 5 and 4 of 24: docs/measurements.md, *A store loaded beside scans in a container*',
    "A machine that times one build's sync": '15.0%, 10.5%: `pair.yml` at 405408c15',
    'One rule for what holds a change': 'half a percent to six: the pairing gate over one build twice, no source named',
    'A landing puts its segments in order twice': '1.1%: counted by `cost`',
    'A store under a cipher under a bound': 'one run of the lag sweep killed: no source named',
    "An open reads a piece's keys within the cache": '398,000 deletes, 48 MB under a cache of 4 MB: no source named',
    'A store under a key, priced on a kernel': 'synced writes at half: pairings, not named',
    'A miss at less than a fault': 'over half of a miss: no source named',
    'A seal threshold that grows with the store': '9 GiB, 5.9, 6, 35, 330: the model of docs/design.md, *Amplification*, and no measurement',
    "The forms' memory from a pool": 'up to a fifth: an earlier heap, at the commit the item names',
    'The closing sync of a never-synced ordered load': 'a third of the loads: hosted runs, not named',
    'Opening at first read costs the point reads': 'every pair of two sittings at ten million keys: a pairing, not named',
    'One copy of a scan for every closure': '5 s and 0.4 MB a site: a program of five scans that is not in the tree',
    'The pass after a full rewrite under a cipher': 'behind encrypted RocksDB in some reps: no committed row holds `supdb-cipher`',
    'The log a store under a cipher keeps': 'most of a byte a byte stored: no committed row holds `supdb-cipher`',
    "A commit's sync that waits most of a second": 'most of a second: no source named; a row holds no commit of a burst apart',
    "The paged log's walk": '32 instructions a record, and five: a count, no source named',
    'A cursor that lends in place': 'behind LMDB in cells the callback wins: `pair.sh supdb-cursor lmdb 300000` (ROADMAP.md at 7e479bd4b has the command); no committed row holds the arm',
    'A scan with the registers it had': '414,979 or less: `lag0_probe` under callgrind, a target and no row\'s',
    "A keyed read's cost a source": '47 instructions: a count, no source named',
    'Records laid for scans': 'faster scans and mixes, point reads level: its figures are in src/ordindex.rs at v0.1.0',
}
COMPUTED = ['The layouts the store picks', 'The default on a small store under a limit', 'Rows the defaults were not chosen on',
            "The first version's row stops a mix", 'What the suite does not run', 'Where the factor over RocksDB comes from',
            'A row from one dedicated machine', 'RocksDB under a small limit, on one heap', "The shuffled load's bytes on disk", 'Latency past one quantity',
            "FASTER's group in the full row", 'A burst and a cold round', 'A burst of updates pays', "A bounded ordered load's commits wait",
            "The ARM Linux runners' class", 'The scales are named', 'A release of the measured commit', "The full rewrite's burst at three million keys"]


def p_rest():
    """What stands on its own, and a look for items this script has never heard of."""
    print('\n' + '=' * 150)
    print('## Figures from the first "### Evidence" on that no row answers: nothing is computed for them')
    start = next((b.first for b in BLOCKS if b.head.startswith('### Evidence')), 0)
    below = [b for b in BLOCKS if b.title and b.first >= start]
    for t, why in OWN.items():
        b = next((b for b in below if b.title.startswith(t)), None)
        say(f'[ROADMAP.md:{b.first}] {b.title} {why}' if b else f'!!! NOT FOUND, its item is gone or renamed: {t} ({why})', '  ')
    print('\n## Items that speak of a row and of a factor and that this script does not know, so written since')
    new = [b for b in below if not any(b.title.startswith(x) for x in COMPUTED + list(OWN))
           and re.search(r'bench/runs/|bench cells|\b(full|bounded|long|quick) rows?\b', b.text[b.body:]) and re.search(r'\d\.\d|\btimes\b|\d%|bench/runs/', b.text[b.body:])]
    for b in new:
        say(f'!!! [ROADMAP.md:{b.first}] {b.title} LOOK AT IT', '  ')
    say('none' if not new else f'{len(new)}', '  ')


def p_table():
    print('\n' + '=' * 150)
    print('## Every figure: the text | these rows | verdict')
    at = None
    for t, key, said, gives, v in TABLE:
        if t != at:
            print(f'  {t}')
            at = t
        short = gives if len(gives) < 110 else gives[:107] + '...'
        print(f'    {key}: {said} | {short} | {v if len(v) < 130 else v[:127] + "..."}')
    bad = [x for x in TABLE if x[4].startswith(('NOT', 'ROUNDED', 'WITHIN', '!!!'))]
    n, gone = sum(x[4].startswith('AS IN') for x in TABLE), sum(x[4].startswith('MISSING') for x in TABLE)
    print(f'  {len(TABLE)} figures, {n} as in the text, {len(bad)} not, {gone} missing, {len(TABLE) - n - len(bad) - gone} to be read by eye')


def main():
    print(f'of {SHORT}: {len(MEMORY)} rows in memory, {len(BASE.long)} long, {len(BASE.first)} of the first version, {len(BASE.held)} held-out; under a limit of {LIMITED}: {len(ASKED)}')
    for name, n in (('full', len(MEMORY)), ('long', len(BASE.long)), ('first-version/quick', len(BASE.first)), ('quick', len(BASE.held)),
                    ('ooc', len(ASKED) or LIMITED == 'newest')):
        if not n:
            print(f'  !!! MISSING: no row of {LIMITED if name == "ooc" else SHORT} in bench/runs/{name}/')
    for (k, b, z), ps in CHOSEN.items():
        if not ps or ps[0] not in ASKED:
            print(f'  the store of {size_name(z)} {KN[k]} {bound_name(b)} is ' + (f'not in {LIMITED}: read from {last(ps[0])}' if ps else 'MISSING everywhere'))
    for (k, z), ps in TWICE.items():
        print(f'  !!! {len(ps)} rows in memory hold the default at {size_name(z)} {KN[k]}: read from the newest, {last(ps[-1])}')
    allrows = [load(p) for p in MEMORY + LIMITS] + [r for _, r in BASE.long + BASE.first + BASE.held]
    mount = [('nobarrier' if 'nobarrier' in (r['machine'].get('filesystem') or '') else 'not said' if not r['machine'].get('filesystem') else 'with barriers') for r in allrows]
    print('  how the disks were mounted: ' + ', '.join(f'{m} {mount.count(m)}' for m in sorted(set(mount)))
          + ' (a sync on a disk mounted nobarrier flushes nothing; final_rows.py refuses one, so a commit of the release\'s rows costs more)')
    for t in ('rows', 'ids'):
        gone = [p for p in NAMED.get(t, []) if not os.path.exists(REPO + p)]
        print(f"  README's `{t}:` names " + (', '.join(map(last, NAMED.get(t, []))) or '!!! NO ROW') + (f'; !!! NOT IN THE TREE: {", ".join(gone)}' if gone else ''))
    for f in (p_program, p_opening, p_layouts, p_small_store, p_values, p_first_version, p_not_run, p_rocksdb, p_machine, p_bound_ratio, p_thirty, p_kills,
              p_presence, p_short_cells, p_burst, p_buffered_burst, p_unsealed, p_ordered_load, p_mixes, p_rewrite_reps, p_cold, p_absent, p_chores, p_rest, p_table):
        try:
            f()
        except Exception:
            print(f'  !!! THIS PASSAGE BROKE OFF ({f.__name__}); the others go on:')
            print(textwrap.indent(traceback.format_exc(), '      '))


if __name__ == '__main__':
    main()
