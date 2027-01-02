"""redapply.py: whether each planted fault of scripts/loom.sh still applies to src, without building one. Run in the repository's root."""
import re,sys
sys.path.insert(0,'scripts')
import edit,shutil,os,tempfile
s=open('scripts/loom.sh').read()
n=0
for m in re.finditer(r"^red (\S+) (\S+)[ \\\n]+.*?<<'EOF'\n(.*?)\nEOF$",s,re.S|re.M):
    name,file,body=m.groups()
    a,b=(body+"\n").split("\n=>\n") if "\n=>\n" in body+"\n" else (None,None)
    d=tempfile.mkdtemp(); shutil.copytree('src',d+'/src')
    try:
        edit.replace(d+'/'+file,a,b.rstrip("\n")); n+=1
    except BaseException as e: print(name,file,'DOES NOT APPLY',e)
    shutil.rmtree(d)
print(n,'apply')
