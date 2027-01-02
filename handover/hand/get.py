#!/usr/bin/env python3
"""get.py NN FOLDER: every finished row json of a machine's hand-over folder, to $HAND/NN/<label>.json (HAND: /tmp/supdb-hand)"""
import subprocess,sys,os,re
nn,folder=sys.argv[1:3]
S=os.environ.get('HAND', '/tmp/supdb-hand')
b=f'origin/claude/final2-row-{nn}'
names=subprocess.run(['git','ls-tree','-r','--name-only',b],capture_output=True,text=True).stdout.split()
out=f'{S}/{nn}'; os.makedirs(out,exist_ok=True)
for n in names:
    if f'{folder}/' not in n or not n.endswith('.json') or '/inflight/' in n: continue
    m=re.search(folder+r'/(?:out/)?([^/]+)/',n)
    d=subprocess.run(['git','show',f'{b}:{n}'],capture_output=True).stdout
    open(f'{out}/{m.group(1)}.json','wb').write(d); print(f'{out}/{m.group(1)}.json',len(d))
