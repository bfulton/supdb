"""beside.py DIR...: a line a cell and variant of beside.sh's output: medians over the runs of the folders, and each run's scans a second."""
import sys, re, glob, statistics as st, collections
got = collections.defaultdict(list)
for d in sys.argv[1:]:
    for f in sorted(glob.glob(d + '/*.txt')):
        m = re.match(r'(.*)-([xo])-\d+\.txt', f.split('/')[-1])
        if not m: continue
        s = open(f).read(); r = {}
        for p in ('before', 'rewrite', 'after'):
            k = re.search(rf'part {p} ([\d.]+) s, (\d+) scans a second, (\d+) writes', s)
            if k: r[p] = (float(k[1]), int(k[2]), int(k[3]))
        if 'after' not in r or 'exit 0' not in s: print(f, 'did not end'); continue
        sec = [(int(a), int(b)) for a, b in re.findall(r'sec rewrite \d+ scans (\d+) writes \d+ slowest_us (\d+)', s)]
        r['low'] = min([a for a, _ in sec[:-1]] or [0]); r['slow'] = max([b for _, b in sec] or [0]) / 1000
        c = dict(re.findall(r'(\w+)=(-?\d+)', (re.search(r'count rewrite (.*)', s) or [0, ''])[1]))
        r['drops'] = int(c.get('upkeep_abandons', 0)); got[m[1], m[2]].append(r)
for name in sorted({k[0] for k in got}):
    for v in 'ox':
        r = got[name, v]
        if not r: continue
        med = lambda f: st.median(map(f, r)); q = sorted(x['rewrite'][1] for x in r)
        print(f"{name} {'cure off' if v == 'o' else 'cure on '} {len(r):3} runs | rewrite {med(lambda x: x['rewrite'][0]):6.2f} s, scans a second beside it: median {st.median(q):8.0f}, mean {st.mean(q):8.0f}, lowest {q[0]}, highest {q[-1]} | lowest second {med(lambda x: x['low']):7.0f} | slowest scan {med(lambda x: x['slow']):5.0f} ms | after {med(lambda x: x['after'][1]):8.0f} | given up {med(lambda x: x['drops']):.0f} times")
