#!/usr/bin/env python3
"""plan.py [NN [SHA]]: the division of the 35 rows over sixteen machines (section 7 of HANDOFF.txt): with nothing, the table and its
check against `final_rows.py --list`; with a machine's number and the commit, the message that gives it its rows (rowmsg.py)."""
import os, subprocess, sys
H = os.path.dirname(os.path.abspath(__file__))
B = os.path.join(H, '../../bench')
XEON = 'Intel(R) Xeon(R) Processor @ %s'
A, C, D, E = XEON % '2.10GHz', XEON % '2.30GHz', XEON % '2.60GHz', XEON % '2.80GHz'
PLAN = {
 '04': (A, 'limit-1gib-10m-durable'),
 '11': (A, 'limit-1.25gib-10m-durable'),
 '10': (A, 'limit-1gib-10m-durable-ids'),
 '08': (A, 'limit-1.25gib-10m-durable-ids'),
 '06': (A, 'limit-1gib-10m-others limit-1.25gib-10m-others limit-1gib-10m-others-ids limit-1.25gib-10m-others-ids'),
 '03': (A, 'limit-1gib-3m-durable limit-1gib-3m-others limit-1.25gib-3m-durable limit-1.25gib-3m-others '
           'limit-1gib-3m-durable-ids limit-1gib-3m-others-ids limit-1.25gib-3m-durable-ids limit-1.25gib-3m-others-ids long-mix100s-A'),
 '01': (A, 'memory-to-1m-durable memory-to-1m-others'),
 '02': (A, 'memory-to-1m-durable-ids memory-to-1m-others-ids'),
 '13': (C, 'memory-3m-durable'),
 '14': (C, 'memory-3m-durable-ids'),
 '09': (C, 'memory-3m-others long-mix100s-A-quarter'),
 '12': (C, 'memory-3m-others-ids long-mix100s-E-quarter'),
 '15': (D, 'held-out long-mix100s-E long-ycsb1-A-quarter'),
 '16': (D, 'long-moves'),
 '07': (E, 'first-version long-ycsb1-A'),
 '05': (E, 'long-updates-uniform long-updates-uniform-quarter'),
}
if len(sys.argv) == 3:
    nn, sha = sys.argv[1:]
    model, rows = PLAN[nn]
    sys.exit(subprocess.call([sys.executable, os.path.join(H, 'rowmsg.py'), nn, sha, model, *rows.split()]))
listed = subprocess.run([sys.executable, '-I', 'scripts/final_rows.py', '--list'], cwd=B, capture_output=True, text=True, check=True).stdout
known = []
for l in listed.splitlines():
    if not l.strip():
        break
    known.append(l.split()[0])
given = [r for _, rows in PLAN.values() for r in rows.split()]
assert len(known) == 35 and sorted(known) == sorted(given), (set(known) ^ set(given), len(known), len(given))
for base in [r for r in known if r.endswith('-ids')]:
    on = {m for m, rows in PLAN.values() for r in rows.split() if r in (base, base[:-4])}
    assert len(on) == 1, base
assert len({m for m, rows in PLAN.values() for r in rows.split() if r.startswith('limit-')}) == 1
for nn, (m, rows) in PLAN.items():
    print(nn, m[-7:], rows)
print('35 rows, each once; a row and its twin on one model; the limited ones on one')
