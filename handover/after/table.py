"""table.py OUT: what pins.sh measured, a line a case and commit: runs, killed, and median (least to most) of the peak, the commits a
second and the longest commit of the runs that ended."""
import sys,re,glob,os,statistics as st
for f in sorted(glob.glob(sys.argv[1]+'/*.txt')):
    ends=re.findall(r'^exit (\d+)',open(f).read(),re.M)
    rows=[(int(c),float(s),int(p),float(l)) for c,s,p,l in re.findall(r'^(\d+) commits, \d+ scans, \d+ gets in ([\d.]+) s, peak (\d+) MiB, longest ([\d.]+) s',open(f).read(),re.M)]
    say=lambda v,d: '%.*f (%.*f-%.*f)'%(d,st.median(v),d,min(v),d,max(v)) if v else '-'
    print(os.path.basename(f)[:-4],'runs',len(ends),'killed',sum(e=='137' for e in ends),'other exits',[e for e in ends if e not in('0','137')],'| peak',say([r[2] for r in rows],0),'| commits/s',say([r[0]/r[1] for r in rows],0),'| longest',say([r[3] for r in rows],3))
