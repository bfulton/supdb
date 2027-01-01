#!/bin/bash
# lab.sh build|run: nine builds of the engine under one small program (main.rs), timed one after the other.
set -u
L=/tmp/lab; R=/home/user/supdb; export CARGO_TARGET_DIR=$L/target
V="r010:v0.1.0 r60e:60ed0fcf4 r84e:84e2f1306 rmain:15b5e3a39 rnew:7762c564f rnosync:7762c564f rlate:7762c564f roff:7762c564f"
vendor() { # NAME COMMIT
  mkdir -p $L/v-$1 $L/p-$1/src; git -C $R archive $2 Cargo.toml src | tar -x -C $L/v-$1
  python3 - $L/v-$1 $1 <<'P'
import re, sys
d, name = sys.argv[1:]
p = d + '/Cargo.toml'; out, keep = [], True
for l in open(p).read().splitlines():
    m = re.match(r'\[+([^\]]+)\]+', l)
    if m: keep = not re.match(r'(dev-dependencies|profile|bench|example|test|bin|workspace)|target\..*dev-dependencies', m.group(1))
    if keep: out.append(l)
s = re.sub(r'crate-type = \[[^\]]*\]', 'crate-type = ["rlib"]', '\n'.join(out) + '\n')
open(p, 'w').write(s)
def sub(f, old, new):
    t = open(d + f).read(); assert t.count(old) == 1, (f, old, t.count(old)); open(d + f, 'w').write(t.replace(old, new))
if name == 'rnosync': sub('/src/db.rs', '    f.sync_all()?;\n    drop(f);\n    vault::rename(&tmp, dir.join(&name))', '    drop(f);\n    vault::rename(&tmp, dir.join(&name))')
if name == 'rlate': sub('/src/db/ords.rs', 'ORDS_LATE: std::time::Duration = std::time::Duration::from_secs(1)', 'ORDS_LATE: std::time::Duration = std::time::Duration::from_secs(600)')
if name == 'roff': sub('/src/db/ords.rs', '            && opts.ords_behind\n', '            && opts.ords_behind && false\n')
P
  cp $L/main.rs $L/p-$1/src/main.rs
  [ $1 = r010 ] && sed -i 's/format!("{:#?}", db.stats())/String::new()/' $L/p-$1/src/main.rs
  printf '[package]\nname = "%s"\nversion = "0.0.0"\nedition = "2021"\n[workspace]\n[dependencies]\nengine = { package = "supdb", path = "%s" }\nlibc = "0.2"\n[profile.release]\ndebug = 1\nlto = true\ncodegen-units = 1\n' $1 $L/v-$1 > $L/p-$1/Cargo.toml
}
if [ "$1" = build ]; then
  for v in $V; do n=${v%%:*}; vendor $n ${v#*:} || { echo "$n not vendored"; exit 1; }
    (cd $L/p-$n && RUSTFLAGS="-Ctarget-cpu=x86-64-v3 -Ctarget-feature=+pclmulqdq" cargo build --release > $L/build-$n.log 2>&1) || { echo "$n not built"; exit 1; }
    echo "$n built $(date -u +%T)"; done; exit 0
fi
go() { n=$1; shift; echo "## $(date -u +%T) $*"; $L/target/release/$n "$1" $L/st "${@:2}"; r=$?; [ $r = 0 ] || echo "$n $* EXIT $r"; rm -rf /tmp/lab/st; }
round() { # ROUNDS NAMES -- ARGS: the names in turn, each round starting one further on
  k=$1; shift; names=(); while [ "$1" != -- ]; do names+=("$1"); shift; done; shift; c=${#names[@]}
  for ((i = 0; i < k; i++)); do for ((j = 0; j < c; j++)); do go ${names[$(((i + j) % c))]} "$@"; done; done
}
for m in nobarrier barrier=1; do
  mount -o remount,$m / || exit 1
  echo "### mounted $(grep ' / ' /proc/mounts)"
  round 10 r010 r60e r84e rmain rnew rnosync rlate roff -- load always 3000000
  round 5 r010 r60e r84e rmain rnew -- burst always 3000000 0 16
done
round 8 r010 rmain rnew -- load always 1000000
round 6 r010 rmain rnew -- absent none 1000000 5000000 2
round 6 r010 rmain rnew -- absent none 3000000 5000000 2
round 4 r010 rmain rnew -- after none 3000000 0 1
round 4 r010 rmain rnew -- after always 3000000 0 1
round 4 r010 rmain rnew -- lag none 3000000 0 1
echo ALLDONE
