#!/bin/sh
# vendor.sh REPO COMMIT DIR: that commit's engine as a crate `supdb` 0.1.9 with nothing but its library.
set -e
mkdir -p "$3"
git -C "$1" archive "$2" Cargo.toml src | tar -x -C "$3"
python3 - "$3/Cargo.toml" <<'P'
import re, sys
p = sys.argv[1]
s = open(p).read()
s = re.sub(r'(?m)^version = "[^"]*"', 'version = "0.1.9"', s, count=1)
out, keep = [], True
for l in s.splitlines():
    m = re.match(r'\[+([^\]]+)\]+', l)
    if m:
        t = m.group(1)
        keep = not (t.startswith('dev-dependencies') or t.startswith('profile') or t.startswith('bench') or t.startswith('example') or t.startswith('test') or t.startswith('bin') or t.startswith('workspace') or t.startswith('target.') and 'dev-dependencies' in t)
    if keep:
        out.append(l)
s = '\n'.join(out) + '\n'
s = re.sub(r'crate-type = \[[^\]]*\]', 'crate-type = ["rlib"]', s)
open(p, 'w').write(s)
P
