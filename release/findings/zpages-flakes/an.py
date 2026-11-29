import re,sys
# an.py TRACE INO_HEX LO HI : adds/deletes in [LO,HI) of the inode, by task, merged into runs
tr,ino,lo,hi=sys.argv[1],sys.argv[2],int(sys.argv[3]),int(sys.argv[4])
pat=re.compile(r'^\s*(.+?)-(\d+)\s+\[\d+\].*?\s([\d.]+): mm_filemap_(add_to|delete_from)_page_cache: dev \S+ ino (\w+) pfn=\S+ ofs=(\d+) order=(\d+)')
runs=[]
for l in open(tr):
    m=pat.match(l)
    if not m or m.group(5)!=ino: continue
    comm,pid,t,kind,_,ofs,order=m.groups(); ofs=int(ofs); n=4096<<int(order)
    if ofs+n<=lo or ofs>=hi: continue
    k=(comm,pid,kind)
    if runs and runs[-1][0]==k and runs[-1][3]==ofs: runs[-1][3]=ofs+n; runs[-1][4]+=1
    else: runs.append([k,float(t),ofs,ofs+n,1])
for k,t,a,b,c in runs:
    print(f"{t:.6f} {k[2][:3]} {k[0]}-{k[1]} [{a},{b}) {(b-a)//4096}p slot {a//262144}")
