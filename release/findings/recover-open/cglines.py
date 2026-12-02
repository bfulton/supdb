#!/usr/bin/env python3
# cglines.py DUMP FN_SUBSTRING [SRC]: self instructions of the functions whose
# name holds the substring, by source line (inlined code under its own file
# and line), most first; with SRC, each line's text beside it.
import re, sys
path, want = sys.argv[1], sys.argv[2]
src = open(sys.argv[3], errors='replace').read().split('\n') if len(sys.argv) > 3 else None
names = {}; files = {}
m = re.match(r'(.*)\.(\d+)$', path)
parts = ['%s.%d' % (m.group(1), k) for k in range(1, int(m.group(2)))] if m else []
for pth in parts + [path]:
    for line in open(pth, errors='replace'):
        mm = re.match(r'c?fn=\((\d+)\) (.*)$', line)
        if mm: names[mm.group(1)] = mm.group(2).strip()
        mm = re.match(r'(?:fl|fi|fe|cfi|cfl)=\((\d+)\) (.*)$', line)
        if mm: files[mm.group(1)] = mm.group(2).strip()
cost = {}; cur = None; curfile = None; skip = False; ln = 0
for line in open(path, errors='replace'):
    mm = re.match(r'fn=\((\d+)\)', line)
    if mm: cur = names.get(mm.group(1), ''); continue
    mm = re.match(r'(fl|fi|fe)=\((\d+)\)', line)
    if mm: curfile = files.get(mm.group(2), mm.group(2)); continue
    if line.startswith('calls='): skip = True; continue
    if re.match(r'c(fn|fi|fl|ob)=', line): continue
    mm = re.match(r'([+\-]?\d+|\*) (\d+)', line)
    if mm and cur is not None:
        t = mm.group(1)
        if t == '*': pass
        elif t[0] in '+-': ln += int(t)
        else: ln = int(t)
        if skip: skip = False; continue
        if want in cur:
            k = (curfile.rsplit('/', 1)[-1] if curfile else '?', ln)
            cost[k] = cost.get(k, 0) + int(mm.group(2))
tot = sum(cost.values())
print('total', tot)
for (f, l), c in sorted(cost.items(), key=lambda kv: -kv[1])[:45]:
    text = src[l - 1].strip()[:90] if src and f == 'db.rs' and 0 < l <= len(src) else ''
    print('%10d %5.1f%%  %s:%d  %s' % (c, 100.0 * c / tot, f, l, text))
