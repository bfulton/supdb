"""The table "Beside FASTER in memory" of docs/measurements.md from rows: fastertab.py numbered=FILE[,FILE...] ids=FILE[,FILE...]
Medians of every rep of the files, supdb-heldpartinplace over faster; a latency is FASTER's over ours. Cells: numbered / ids."""
import json,sys,statistics as st
OURS,THEIRS='supdb-heldpartinplace','faster'
SIZES=[10_000,100_000,1_000_000,3_000_000]
rows={}
for a in sys.argv[1:]:
    k,fs=a.split('=',1); rows[k]=[json.load(open(f)) for f in fs.split(',')]
def med(k,arm,w,q,size):
    v=[x for r in rows[k] for m in r['measurements'] if (m['arm'],m['workload'],m['quantity'],m.get('size'))==(arm,w,q,size) for x in m['samples']]
    return st.median(v) if v else None
def cell(k,w,q,size,up=True):
    a,b=(med(k,x,w,q,size) for x in(OURS,THEIRS))
    if not a or not b: return None
    return a/b if up else b/a
LINES=[('Ordered load','load','ops_per_s',1),('Shuffled load','load-shuffled','ops_per_s',1),('Ordered load, commit p99','load','commit_p99_us',0),('Shuffled load, commit p99','load-shuffled','commit_p99_us',0)]
LINES+=[(f'Point reads, {n} thread'+('s' if n>1 else ''),'read',f'reads_per_s_{n}t',1) for n in(1,2,3)]
LINES+=[(f'Absent keys, {n} thread'+('s' if n>1 else ''),'read-absent',f'reads_per_s_{n}t',1) for n in(1,2,3)]
LINES+=[('Point read p99','read-latency','p99_us',0),('Point reads, cold caches','read-cold','reads_per_s',1)]
LINES+=[(f'Mix {x}, hot keys adjacent',f'mix100-{x}','ops_per_s',1) for x in 'ABCDF']+[(f'Mix {x}',f'mix100s-{x}','ops_per_s',1) for x in 'ABCDF']
LINES+=[(f'YCSB {x}, a commit an operation',f'ycsb1-{x}','ops_per_s',1) for x in 'ABCDF']
LINES+=[('Updates of 1% of the keys at once','scan-lag','updates_per_s_upd1pct',1),('of 10%','scan-lag','updates_per_s_upd10pct',1),('of every key','scan-lag','updates_per_s_upd100pct',1)]
LINES+=[(f'Reads beside {n},000 updates a second',f'beside-{n}k','reads_per_s',1) for n in(10,30,100)]
LINES+=[('Reads beside a full rewrite','beside-rewrite','reads_per_s',1),('The rewrite beside them','beside-rewrite','updates_per_s',1)]
print('| | '+' | '.join(f'{s:,}'+(' keys' if s==10_000 else '') for s in SIZES)+' |'); print('|---'*(len(SIZES)+1)+'|')
won=lost=level=0
for name,w,q,up in LINES:
    out=[]
    for s in SIZES:
        v=[cell(k,w,q,s,up) for k in('numbered','ids') if k in rows]
        out.append(' / '.join('%.2f'%x if x else '-' for x in v))
        for x in v:
            if x: won+=x>1.05; lost+=x<0.95; level+=0.95<=x<=1.05
    print(f'| {name} | '+' | '.join(out)+' |')
print(f'\nahead in {won}, within a twentieth in {level}, behind in {lost}',file=sys.stderr)
