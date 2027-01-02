"""The long rows as one table for docs/measurements.md: longtab.py ROW.json...   Means over a row's runs of each arm."""
import json,sys,statistics as st,collections
rows=[json.load(open(f)) for f in sys.argv[1:]]
NAME={'supdb':'Supdb','lmdb':'LMDB','lmdb-nordahead':'LMDB','rocksdb-tuned-memtable':'RocksDB','rocksdb-tuned':'RocksDB','rocksdb-tuned-lz4':'RocksDB, LZ4','supdb-heldinplace':'Supdb, a write at a time','supdb-heldpartinplace':'Supdb, a write at a time','faster':'FASTER'}
print('| workload | memory | arm | operations a second | the slowest second, of the mean | a commit\'s p99, µs | bytes to the device an operation | owed at the end, s |')
print('|---|---|---|--:|--:|--:|--:|--:|')
def key(r): 
    w={x['workload'] for x in r['runs']}; return (sorted(w)[0], r['machine'].get('mem_limit_bytes') or 0)
for r in sorted(rows,key=key):
    lim=r['machine'].get('mem_limit_bytes'); lim=f'{lim>>20} MiB' if lim else 'all in memory'
    of=collections.OrderedDict()
    for x in r['runs']:
        if x['workload']=='moves': continue
        of.setdefault((x['workload'],x['arm']),[]).append(x)
    for (w,a),xs in of.items():
        rate=[]; worst=[]; p99=[]; dev=[]; owe=[]; cut=0
        for x in xs:
            l=x['line']; o=l['ops']
            if x.get('killed') or not o: cut+=1; continue
            n=sum(o); rate.append(n/l['secs']); worst.append(min(o)/(n/len(o)))
            p=[v for v in l['commit_p99_us'] if v]; p99.append(st.median(p) if p else 0)
            e=x.get('end') or {}
            if 'device_start' in e: dev.append((e['device_stop']-e['device_start'])/n); owe.append(e['settle_secs'])
        if not rate: print(f'| `{w}` | {lim} | {NAME.get(a,a)} | killed in {cut} of {len(xs)} | | | | |'); continue
        m=st.mean
        print(f"| `{w}` | {lim} | {NAME.get(a,a)} | {m(rate):,.0f} | {m(worst):.0%} | {m(p99):,.0f} | {m(dev):,.0f} | {m(owe):.1f} |"+(f' killed {cut}' if cut else ''))
