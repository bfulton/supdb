"""Per-address self Ir of named functions from a callgrind --dump-instr=yes file.

usage: instr.py OUT FUNC [FUNC...]  -> prints 'func<TAB>addr<TAB>file:line<TAB>Ir' rows
Also: instr.py --totals OUT FUNC...  prints each function's self total (to check
against callgrind_annotate).
Positions are 'instr line'; subpositions may be absolute (0x.. / decimal),
relative (+n / -n) or '*' (same). The line after a calls= line is the call's
inclusive cost at the call site: it moves the position but is not self cost.
calls= target positions do not move the position.
"""
import sys, re, collections

def parse(path, want):
    names = {'fn': {}, 'fl': {}, 'fi': {}, 'fe': {}, 'ob': {}, 'cfn': {}, 'cfi': {}, 'cfl': {}, 'cob': {}}
    # cfi/cfl share the file table with fl/fi/fe; cob with ob; cfn with fn
    files = {}; fns = {}; objs = {}
    def resolve(kind, val):
        m = re.match(r'\((\d+)\)(?:\s+(.*))?$', val)
        table = fns if kind in ('fn', 'cfn') else files if kind in ('fl', 'fi', 'fe', 'cfi', 'cfl') else objs
        if m:
            i = int(m.group(1))
            if m.group(2) is not None:
                table[i] = m.group(2)
            return table[i]
        return val
    cur_fn = None; cur_file = None; fl_file = None
    last_addr = 0; last_line = 0
    after_calls = False
    rows = collections.defaultdict(collections.Counter)  # fn -> (addr, file, line) -> Ir
    def sub(tok, last):
        if tok == '*':
            return last
        if tok[0] in '+-':
            return last + int(tok, 0)
        return int(tok, 0)
    for raw in open(path):
        line = raw.rstrip('\n')
        if not line or line[0] == '#':
            continue
        c = line[0]
        if c.isdigit() or c in '+-*':
            toks = line.split()
            a = sub(toks[0], last_addr); l = sub(toks[1], last_line)
            last_addr, last_line = a, l
            if after_calls:
                after_calls = False
                continue
            if cur_fn in want:
                ir = int(toks[2]) if len(toks) > 2 else 0
                rows[cur_fn][(a, cur_file, l)] += ir
            continue
        key, _, val = line.partition('=')
        if key == 'fn':
            cur_fn = resolve('fn', val); cur_file = fl_file
        elif key == 'fl':
            fl_file = resolve('fl', val); cur_file = fl_file
        elif key in ('fi', 'fe'):
            cur_file = resolve(key, val)
        elif key in ('cfi', 'cfl'):
            resolve(key, val)
        elif key == 'cfn':
            resolve('cfn', val)
        elif key in ('ob', 'cob'):
            resolve(key, val)
        elif key == 'calls':
            after_calls = True
        # other header lines ignored
    return rows

if __name__ == '__main__':
    args = sys.argv[1:]
    totals = False
    if args[0] == '--totals':
        totals = True; args = args[1:]
    out, want = args[0], set(args[1:])
    rows = parse(out, want)
    for fn in sorted(want):
        r = rows.get(fn, {})
        if totals:
            print(f'{sum(r.values()):>14,}  {fn}  ({len({k[0] for k in r})} addresses)')
        else:
            for (a, f, l), ir in sorted(r.items()):
                print(f'{fn}\t{a:#x}\t{f}:{l}\t{ir}')
