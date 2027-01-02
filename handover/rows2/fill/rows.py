"""rows.py: the result rows of one commit, merged, for the scripts that compute the figures the documents quote.

    from rows import Rows
    R = Rows(short, limited=None, runs='/home/user/supdb/bench/runs')
    R.v(arm, workload, quantity, size, keys='n', bound=0)   -> the samples (a list, rounds in order) or None
    R.med(...)                                               -> their median or None
    R.ratio(a, c, workload, quantity, size, keys, bound)     -> (median of a over median of c, the lowest round, the highest round, rounds)
                                                                with OURS FIRST; a rate's is a/c, a cost's or a latency's is c/a, so above 1 is a better
    R.raw(a, c, ...)                                         -> the same with no turning: always a over c
    R.file(arm, size, keys, bound)                           -> the row file (under bench/) that holds the cell
    R.sizes(arm, keys, bound), R.arms(keys, bound), R.cells(arm, keys, bound)
    R.long                                                   -> [(file, row)] of the long rows; R.first, R.held: first-version's and held-out's row

keys: 'n' consecutive numbers, 'i' random ids. bound: 0 in memory, else bytes (2**30, 5 * 2**28).
One store's arms can stand in two files (the synced arms and the others): they are merged. An arm in both keeps each file's samples
apart, so a ratio is always of two arms of one file (`file=` picks one); R.ratio says None where no file holds both."""
import glob, json, statistics as st

BENCH = '/home/user/supdb/bench/'
RATE = lambda q: 'per_s' in q and not q.startswith(('offered', 'cpu'))


class Rows:
    def __init__(self, short, limited=None, runs=BENCH + 'runs'):
        self.runs = runs
        self.d = {}
        self.files = {}
        limited = limited or short
        pick = lambda sub, s: sorted(glob.glob(f'{runs}/{sub}/*-{s[:7]}.json'))
        self.rows = [(p, json.load(open(p))) for p in pick('full', short) + pick('ooc', limited)]
        for p, r in self.rows:
            k = 'i' if r.get('keys') == 'Ids' else 'n'
            b = r['machine'].get('mem_limit_bytes') or 0
            for m in r['measurements']:
                key = (k, b, m.get('size'), m['arm'], m['workload'], m['quantity'])
                self.d.setdefault(key, {})[p] = m['samples']
        self.long = [(p, json.load(open(p))) for p in pick('long', short)]
        self.first = [(p, json.load(open(p))) for p in pick('first-version/quick', short)]
        self.held = [(p, json.load(open(p))) for p in pick('quick', short)]

    def v(self, arm, w, q, size, keys='n', bound=0, file=None):
        by = self.d.get((keys, bound, size, arm, w, q))
        if not by:
            return None
        return by.get(file) if file else next(iter(by.values()))

    def med(self, *a, **k):
        x = [s for s in (self.v(*a, **k) or []) if s is not None]
        return st.median(x) if x else None

    def both(self, a, c, w, q, size, keys='n', bound=0):
        x = self.d.get((keys, bound, size, a, w, q)) or {}
        y = self.d.get((keys, bound, size, c, w, q)) or {}
        for p in x:
            if p in y:
                return x[p], y[p], p
        return None

    def raw(self, a, c, w, q, size, keys='n', bound=0):
        t = self.both(a, c, w, q, size, keys, bound)
        if not t:
            return None
        x, y, _ = t
        rr = [u / v for u, v in zip(x, y) if u and v]
        mx, my = [u for u in x if u is not None], [v for v in y if v is not None]
        if not rr or not st.median(my):
            return None
        return st.median(mx) / st.median(my), min(rr), max(rr), len(rr)

    def ratio(self, a, c, w, q, size, keys='n', bound=0):
        if RATE(q):
            return self.raw(a, c, w, q, size, keys, bound)
        t = self.raw(c, a, w, q, size, keys, bound)
        return t

    def file(self, arm, size, keys='n', bound=0):
        for (k, b, z, a, w, q), by in self.d.items():
            if (k, b, z, a) == (keys, bound, size, arm):
                return next(iter(by))[len(BENCH):]
        return None

    def sizes(self, arm, keys='n', bound=0):
        return sorted({z for (k, b, z, a, w, q) in self.d if (k, b, a) == (keys, bound, arm) and z})

    def arms(self, keys='n', bound=0):
        return sorted({a for (k, b, z, a, w, q) in self.d if (k, b) == (keys, bound)})

    def cells(self, arm, keys='n', bound=0):
        return sorted({(w, q) for (k, b, z, a, w, q) in self.d if (k, b, a) == (keys, bound, arm)})


def faster_arm(R, keys='n', bound=0):
    """Supdb's arm beside FASTER in these rows: supdb-heldpartinplace, or the older rows' supdb-heldinplace."""
    have = R.arms(keys, bound)
    return next((a for a in ('supdb-heldpartinplace', 'supdb-heldinplace') if a in have), None)


if __name__ == '__main__':
    import sys
    R = Rows(*sys.argv[1:3])
    for p, r in R.rows:
        print(p[len(BENCH):], r.get('keys') or 'Numbered', (r['machine'].get('mem_limit_bytes') or 0) / 2**30,
              sorted({m.get('size') for m in r['measurements'] if m.get('size')}), len({m['arm'] for m in r['measurements']}), 'arms')
    for name in ('long', 'first', 'held'):
        for p, r in getattr(R, name):
            print(name, p[len(BENCH):])
