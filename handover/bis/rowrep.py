"""rowrep.py REGEX ROW.json...: each rep's value of the cells whose 'arm workload quantity' match."""
import json, re, sys
rx = re.compile(sys.argv[1])
for p in sys.argv[2:]:
    d = json.load(open(p)); m = d['machine']
    asked = d.get('asked') or {}
    print("==", p.split('/')[-1], m.get('cpu') or m.get('cpu_model') or '', {k: asked[k] for k in asked if k in ('bound','ids','size')}, [k for k in asked][:6])
    for c in d['measurements']:
        name = f"{c['arm']} {c.get('size')} {c['workload']} {c['quantity']}"
        if rx.search(name): print("   %-70s" % name, [float(f"{x:.4g}") for x in c['samples']])
