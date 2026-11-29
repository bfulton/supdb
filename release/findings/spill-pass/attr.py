"""Attribute a function's per-address self Ir by inline frame (addr2line -f -i -C).

usage: attr.py OUT BIN FUNC TAG   writes D/TAG.addr.tsv (addr, Ir, chain) and prints
sums by innermost function, by the first frame under FUNC (what was inlined
into it at the top), and by innermost file:line.
"""
import sys, subprocess, collections, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import instr
out, binp, fn, tag = sys.argv[1:5]
D = os.path.dirname(os.path.abspath(__file__))
rows = instr.parse(out, {fn})[fn]
byaddr = collections.Counter()
for (a, f, l), ir in rows.items():
    byaddr[a] += ir
addrs = sorted(byaddr)
p = subprocess.run(['addr2line', '-f', '-i', '-C', '-a', '-e', binp], input='\n'.join(f'{a:#x}' for a in addrs) + '\n',
                   capture_output=True, text=True, check=True)
chains = {}; cur = None; buf = []
for line in p.stdout.splitlines():
    if line.startswith('0x') and len(buf) % 2 == 0:
        if cur is not None: chains[cur] = buf
        cur = int(line, 16); buf = []
    else:
        buf.append(line)
if cur is not None: chains[cur] = buf
def short(path_line):
    pl = path_line.split(' (discriminator')[0]
    for pre in ('/tmp/supdb-cost/src/', '/rustc/0ef1bc386059596dada8fb65b50425aab2ea637a/'):
        if pl.startswith(pre): pl = pl[len(pre):]
    return pl
inner = collections.Counter(); top = collections.Counter(); fline = collections.Counter(); topline = collections.Counter()
with open(f'{D}/{tag}.addr.tsv', 'w') as w:
    for a in addrs:
        c = chains[a]
        frames = [(c[i], short(c[i+1])) for i in range(0, len(c), 2)]  # innermost first
        ir = byaddr[a]
        w.write(f'{a:#x}\t{ir}\t' + ' <- '.join(f'{f}@{l}' for f, l in frames) + '\n')
        inner[frames[0][0]] += ir
        fline[frames[0][1]] += ir
        # the frame just under the containing function: the outermost inlined callee
        if len(frames) >= 2:
            top[frames[-2][0]] += ir
            topline[frames[-1][1]] += ir   # the line in the containing function's own source
        else:
            top['(own)'] += ir
            topline[frames[-1][1]] += ir
total = sum(byaddr.values())
print(f'== {tag}: {fn} total {total:,} over {len(addrs)} addresses')
for name, cnt in (('innermost function', inner), ('top inlined callee', top), ('innermost file:line', fline), ('own-source line (outermost frame)', topline)):
    with open(f'{D}/{tag}.by-{name.split()[0]}-{name.split()[1].replace(":", "")}.tsv', 'w') as w:
        for k, v in cnt.most_common():
            w.write(f'{v}\t{k}\n')
