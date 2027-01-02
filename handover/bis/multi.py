#!/usr/bin/env python3
"""multi.py SHORT...: adds to the tree of pair010.patch one arm for each of main's commits named
(supdb-SHORT and supdb-SHORT-nosync), from the engine vendored at bench/vendor/SHORT-engine.
Run at the root of the tree, once."""
import re, subprocess, sys
names = sys.argv[1:]
import os
for i, x in [(-20, "v0.1.0")] * (not os.path.isdir("bench/vendor/v010-engine")) + list(enumerate(names)):
    d = "bench/vendor/v010-engine" if x == "v0.1.0" else f"bench/vendor/{x}-engine"
    subprocess.run(f"mkdir -p {d} && git archive {x} Cargo.toml src | tar -x -C {d}", shell=True, check=True)
    p = d + "/Cargo.toml"
    out, keep = [], True
    for l in open(p).read().splitlines():
        m = re.match(r"\[+([^\]]+)\]+", l)
        if m:
            keep = not re.match(r"(dev-dependencies|profile|bench|example|test|bin|workspace)|target\..*dev-dependencies", m.group(1))
        if keep:
            out.append(l)
    s = "\n".join(out) + "\n"
    s = re.sub(r'(?m)^version = "[^"]*"', f'version = "0.1.{20 + i}"', s, count=1)
    s = re.sub(r"crate-type = \[[^\]]*\]", 'crate-type = ["rlib"]', s)
    open(p, "w").write(s)
def sub(path, old, new):
    s = open(path).read()
    assert s.count(old) == 1, (path, old, s.count(old))
    open(path, "w").write(s.replace(old, new))
if names:
    # Two engines are two packages of one name, which a workspace does not take as members.
    sub("bench/Cargo.toml", "\n[workspace]\n", '\n[workspace]\nexclude = ["vendor"]\n')
dep = 'supdb010 = { package = "supdb", path = "vendor/v010-engine" }\n'
sub("bench/Cargo.toml", dep, dep + "".join(f'e{x} = {{ package = "supdb", path = "vendor/{x}-engine" }}\n' for x in names))
sub("bench/src/pair010.rs", "adapter!(new, supdb);\n", "adapter!(new, supdb);\n" + "".join(f"adapter!(m{x}, e{x});\n" for x in names))
last = '        _ => return Err(format!("no arm named {arm}")),\n'
sub("bench/src/pair010.rs", last, "".join(f'        "supdb-{x}" => Box::new(m{x}::Arm::open(dir, "supdb-{x}", true)?),\n        "supdb-{x}-nosync" => Box::new(m{x}::Arm::open(dir, "supdb-{x}-nosync", false)?),\n' for x in names) + last)
f = "bench/src/engines.rs"
sub(f, '        "supdb-010" | "supdb-020" => return', '        "supdb-010" | "supdb-020"' + "".join(f' | "supdb-{x}"' for x in names) + " => return")
sub(f, '        "supdb-010-nosync" | "supdb-020-nosync" => return', '        "supdb-010-nosync" | "supdb-020-nosync"' + "".join(f' | "supdb-{x}-nosync"' for x in names) + " => return")
sub(f, '        "supdb-010" | "supdb-020" | "supdb-010-nosync" | "supdb-020-nosync" => {', '        "supdb-010" | "supdb-020" | "supdb-010-nosync" | "supdb-020-nosync"' + "".join(f' | "supdb-{x}" | "supdb-{x}-nosync"' for x in names) + " => {")
print("arms:", " ".join(f"supdb-{x} supdb-{x}-nosync" for x in names))
