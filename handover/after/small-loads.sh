#!/bin/bash
# small-loads.sh BASE: the instructions of the suite's ordered load of few keys at BASE and at this tree, a whole program each, by
# function: bench/examples/load_only.rs built on both sides by handover/iso/cost-lite.sh, which leaves its programs in
# /tmp/supdb-cost/bin, and counted as scripts/cost.sh counts one. Nothing else may run on the machine. $OUT/table.txt the totals, a
# second count of each side beside the first; $OUT/by-N-ARM.txt the functions that moved.
set -u
cd "$(git rev-parse --show-toplevel)" || exit 1
OUT=${OUT:-/tmp/small}; B=/tmp/supdb-cost/bin; mkdir -p "$OUT"
[ -x $B/head/load_only ] || sh handover/iso/cost-lite.sh "$1" load_durable commit_durable commit_buffered > "$OUT/lite.log" 2>&1
[ -x $B/head/load_only ] && [ -x $B/base/load_only ] || { echo "no programs in $B"; tail -5 "$OUT/lite.log"; exit 1; }
for arm in supdb supdb-nosync supdb-ingest; do for n in 100 1000 3000 10000 30000; do
  for side in base head base2 head2; do
    sh scripts/cost.sh --counted "$OUT/$side-$n-$arm" "" $B/${side%2}/load_only $arm $n 1 || echo "$side $n $arm exit $?" >> "$OUT/table.txt"
    callgrind_annotate --inclusive=no --threshold=100 "$OUT/$side-$n-$arm.out" > "$OUT/$side-$n-$arm.self" 2>/dev/null
  done
  python3 - "$OUT" "$n" "$arm" >> "$OUT/table.txt" <<'PY'
import re, sys
out, n, arm = sys.argv[1:4]
def read(side):
    f, tot = {}, 0
    for l in open(f'{out}/{side}-{n}-{arm}.self'):
        m = re.match(r'\s*([\d,]+)(?: \([^)]*\))?\s+(.*)', l)
        if not m: continue
        v = int(m.group(1).replace(',', ''))
        if 'PROGRAM TOTALS' in l: tot = v; continue
        name = re.sub(r'^\S*?:(?=[^:])', '', m.group(2)); name = re.sub(r' \[.*\]$', '', name)
        f[name] = f.get(name, 0) + v
    return f, tot
s = {k: read(k) for k in ('base', 'head', 'base2', 'head2')}
t = {k: v[1] for k, v in s.items()}
print(f'{arm} {n} keys: base {t["base"]:,} and {t["base2"]:,}, head {t["head"]:,} and {t["head2"]:,}: {(t["head"] - t["base"]) / int(n):+.1f} a key, {100 * (t["head"] / max(t["base"], 1) - 1):+.2f}%')
b, h = s['base'][0], s['head'][0]
with open(f'{out}/by-{n}-{arm}.txt', 'w') as o:
    for k in sorted(set(b) | set(h), key=lambda k: -abs(h.get(k, 0) - b.get(k, 0)))[:60]:
        print(f'{h.get(k, 0) - b.get(k, 0):+12,} {b.get(k, 0):12,} {h.get(k, 0):12,}  (again {s["head2"][0].get(k, 0) - s["base2"][0].get(k, 0):+,})  {k[:150]}', file=o)
PY
  echo "$arm $n done $(date -u +%T)" >> "$OUT/progress"
done; done
echo ALLDONE >> "$OUT/progress"
