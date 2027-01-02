#!/usr/bin/env python3
"""show.py NUMBER...: what the switch of each planted fault changes, as a diff of the line or lines it stands in (an edit often holds the
switches of several faults: `crate::zz(N)` is the one of fault N, and every other is off), and the tests named for it, in the order run.py tries them."""
import sys, re, difflib, pathlib
H = pathlib.Path(__file__).resolve().parent
LISTS = ['faults7', 'faults-cut4', 'faults-pins3', 'faults-table', 'faults5', 'faults-old', 'faults9', 'faults10']
edits, tests = [], {}
for l in LISTS:
    g = {}; exec((H / (l + '.py')).read_text(), g)
    here = []
    for num, file, old, new in g['F']:
        nums = {int(x) for x in re.findall(r'(?:ZZ|zz)\((\d+)\)', new)} | ({num} if num else set())
        edits.append((l, nums, file, old, new.replace('ZZ(', 'crate::zz('))); here += nums
    for k, v in g.get('FAILS', {}).items():
        for n in (range(k[0], k[1] + 1) if isinstance(k, tuple) else [k]): tests.setdefault(n, []).extend(v)
    for n in here: tests.setdefault(n, []).extend(t for t in g.get('ALSO', []) if t not in tests.get(n, []))
for n in map(int, sys.argv[1:]):
    hit = [e for e in edits if n in e[1]]
    print(f'## {n}' + ('' if hit else ': not planted'))
    for l, nums, file, old, new in hit:
        print(f'{file} ({l}.py)')
        for d in difflib.unified_diff(old.split('\n'), new.split('\n'), lineterm='', n=3):
            if d[:3] not in ('---', '+++') and d[:2] != '@@': print('   ', d)
    print('tests named:', ', '.join(tests.get(n, [])) or 'none', '\n')
