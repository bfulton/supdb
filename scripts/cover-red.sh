#!/bin/sh
# The cover group's verdict held to failing where it must, over a run's own
# directory (scripts/cover.sh calls this after the tests and before its
# report): a report that has not said "could not read" of counts that are
# missing or wrong has earned no "lines unreached" of the run's.
#
#   sh scripts/cover-red.sh DIR      # DIR: a run's, with raw/, objects.txt and runs.log
#
# Each case is the run's directory with one thing wrong, and must end with
# exit 1 and its own words; the last line is `cover-red: every case red`.
#   no counts          raw/ is empty: no process left a profile
#   a cut count file   one process's file is its first half
#   no binary named    objects.txt is empty
#   a binary gone      objects.txt names a file that is not there
#   a binary's gone    every count file of one binary is removed
#   another build's    the counts are read against a binary they are not of
#                      (the shell, in place of the run's binaries)
#   a stranger's       the run's binaries all but one: the profile holds the
#                      counts of a binary the run does not name
#   a binary idle      the run's log has a binary in which no test passed
#   counts dropped     llvm-cov's report reads each function as never entered
# of a function that one binary of two calls and has compiled into it, its count
# is in the report, where one export of both binaries loses it;
# and of the profile's functions against the report's, by hand, each exit 1:
#   counts dropped     a function counted reads as never entered, or is gone
#   counts of nothing  no function is counted
# and of scripts/cover.py alone, each exit 2:
#   no source          an lcov file with no record under src/
#   a file never run   an lcov file in which no line of a source was reached
#   another tree       an lcov file counting a line past a source's end
# and the reader of the source held to a fixture: a test attribute's item,
# statement and module are no lines of the engine's, and a line is named by
# the items it lies in; and the list's hold, over counts made by hand: a
# function with more lines unreached than its row, or with some and no row,
# is exit 1 and `cover: RED`, the same counts with their rows are green, a
# row a run counts fewer for is said and green, a line of closing braces is
# no line, and a list that does not read is exit 2.
set -eu
cd "$(dirname "$0")/.."

dir=${1:?the run directory}
[ -d "$dir/raw" ] && [ -s "$dir/objects.txt" ] && [ -s "$dir/runs.log" ] || {
  echo "cover-red: $dir is no run's directory" >&2
  exit 2
}
# By its whole path: the cases link to its files from elsewhere.
dir=$(cd "$dir" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# A copy of the run's directory by links, for a case to damage.
fresh() {
  rm -rf "$work/case"
  mkdir -p "$work/case/raw"
  for f in "$dir"/raw/*.profraw; do
    ln -s "$f" "$work/case/raw/"
  done
  cp "$dir/objects.txt" "$dir/runs.log" "$work/case/"
}

# The case must fail, with the words it is for.
red() {
  name=$1 words=$2
  status=0
  out=$(sh scripts/cover.sh report "$work/case" 2>&1) || status=$?
  if [ "$status" -ne 1 ]; then
    printf '%s\n' "$out" | tail -n 5
    echo "cover-red: $name: the report's exit is $status, not 1" >&2
    exit 1
  fi
  printf '%s\n' "$out" | tail -n 1 | grep -qF "$words" || {
    printf '%s\n' "$out" | tail -n 5
    echo "cover-red: $name: the report's last line does not say: $words" >&2
    exit 1
  }
  echo "cover-red: $name: red"
}

# A log of two binaries, the first with the failure: its test, its binary
# and its words are said, and nothing of a test that passed.
cat >"$work/log" <<'EOF'
     Running tests/one.rs (one-1)
test good ... ok
test bad ... FAILED

failures:

---- bad stdout ----
thread 'bad' panicked at tests/one.rs:1:1:
the words

failures:
    bad

test result: FAILED. 1 passed; 1 failed
     Running tests/two.rs (two-2)
test fine ... ok
test result: ok. 1 passed; 0 failed
     Running tests/three.rs (three-3)
test result: ok. 0 passed; 0 failed; 2 ignored
     Running tests/four.rs (four-4)
test result: ok. 10 passed; 0 failed
     Running tests/five.rs (five-5)
running 0 tests
   Doc-tests supdb

---- src/lib.rs - f (line 1) stdout ----
of a doc test
EOF
want="     Running tests/one.rs (one-1)
---- bad stdout ----
thread 'bad' panicked at tests/one.rs:1:1:
the words
   Doc-tests supdb
---- src/lib.rs - f (line 1) stdout ----
of a doc test"
[ "$(sh scripts/cover.sh failed "$work/log")" = "$want" ] || {
  echo "cover-red: a failed test is not said: $(sh scripts/cover.sh failed "$work/log")" >&2
  exit 1
}
echo "cover-red: a failed test: said"
# And of the binaries in which none passed: the third, all of its tests
# ignored, and the fifth, with none and no result.
want="     Running tests/three.rs (three-3)
     Running tests/five.rs (five-5)"
[ "$(sh scripts/cover.sh empty "$work/log")" = "$want" ] || {
  echo "cover-red: a binary that ran no test is not said: $(sh scripts/cover.sh empty "$work/log")" >&2
  exit 1
}
echo "cover-red: a binary that ran no test: said"

# The report held to the profile's functions: one counted under two hashes,
# entered in the report; one that is not; one the report does not have; one
# never entered; and one not the engine's, which reads as never entered.
functions() { # name entries...
  name=$1
  shift
  for n in "$@"; do
    printf '  %s:\n    Hash: 0x%s\n    Counters: 1\n    Function count: %s\n' "$name" "$n" "$n"
  done
}
entered() { # exit words
  status=0
  out=$(python3 scripts/cover.py --entered "$work/functions" "$work/in.lcov" 2>&1) || status=$?
  if [ "$status" -ne "$1" ] || ! printf '%s\n' "$out" | tail -n 1 | grep -qF "$2"; then
    echo "cover-red: counts dropped: exit $status and not $1, or its last line does not say '$2': $out" >&2
    exit 1
  fi
}
{ functions _R5supdb_two 0 7; functions _R5supdb_none 0; functions rmdir 3; } >"$work/functions"
printf 'FNDA:7,_R5supdb_two\nFNDA:0,_R5supdb_two\nFNDA:0,_R5supdb_none\nFNDA:0,rmdir\n' >"$work/in.lcov"
entered 0 ""
functions _R5supdb_lost 9 >>"$work/functions"
entered 1 "could not read the profile: 1 of the 2 functions it counts read as never entered"
echo 'FNDA:0,_R5supdb_lost' >>"$work/in.lcov"
entered 1 "could not read the profile: 1 of the 2 functions it counts read as never entered"
echo "cover-red: counts dropped: red"
functions _R5supdb_none 0 >"$work/functions"
entered 1 "counts an entry of no function"
echo "cover-red: counts of nothing: red"

fresh
rm -f "$work/case/raw/"*.profraw
red "no counts" "could not read the profile: no process left its counts"

fresh
big=$(ls -S "$dir"/raw/*.profraw | head -n 1)
rm "$work/case/raw/$(basename "$big")"
head -c "$(($(wc -c <"$big") / 2))" "$big" >"$work/case/raw/$(basename "$big")"
red "a cut count file" "could not read the profile: llvm-profdata"

fresh
: >"$work/case/objects.txt"
red "no binary named" "could not read the profile: $work/case/objects.txt names no binary"

fresh
echo "$work/gone" >>"$work/case/objects.txt"
red "a binary gone" "a binary the run names, is gone"

fresh
small=$(ls -S "$dir"/raw/*.profraw | tail -n 1)
sig=$(basename "$small" | sed 's/-[0-9]*\.profraw$//')
rm -f "$work/case/raw/$sig"-*.profraw
red "a binary's gone" "left no counts"

fresh
command -v sh >"$work/case/objects.txt"
red "another build's" "left no counts"

fresh
sed '$d' "$dir/objects.txt" >"$work/case/objects.txt"
red "a stranger's" "the counts of a binary the run does not name"

fresh
printf '     Running tests/idle.rs (idle-1)\ntest result: ok. 0 passed; 0 failed; 2 ignored\n' >>"$work/case/runs.log"
red "a binary idle" "no test of the binaries above passed"

# A python3 that takes every entry out of the report before it is compared.
fresh
mkdir "$work/bin"
cat >"$work/bin/python3" <<EOF
#!/bin/sh
if [ "\$2" = --entered ]; then
  sed 's/^FNDA:[0-9]*,/FNDA:0,/' "\$4" >"\$4.none" && mv "\$4.none" "\$4" || exit 9
fi
exec $(command -v python3) "\$@"
EOF
chmod +x "$work/bin/python3"
path=$PATH
PATH="$work/bin:$PATH"
red "counts dropped" "functions it counts read as never entered"
PATH=$path

# A function of a library compiled where it is called, by the second binary of
# two: its count is in the report. One export of both loses it or not by the
# name of the directory they are built in, so names are tried until one does:
# half of them do.
host=$(rustc -vV | sed -n 's/^host: //p')
tools="$(rustc --print sysroot)/lib/rustlib/$host/bin"
two_binaries() { # directory
  mkdir "$1"
  # From here, where rustc is the tree's toolchain, whose tools read the counts.
  echo 'pub fn small(x: u64) -> u64 { x + 1 } pub fn other() -> u64 { std::process::id().into() }' >"$1/small.rs"
  echo 'fn main() { println!("{}", small::other()); }' >"$1/first.rs"
  echo 'fn main() { println!("{}", small::small(small::other())); }' >"$1/second.rs"
  rustc -O -C instrument-coverage --crate-type rlib --out-dir "$1" "$1/small.rs" || return 1
  for b in first second; do
    rustc -O -C instrument-coverage --extern "small=$1/libsmall.rlib" --out-dir "$1" "$1/$b.rs" &&
      LLVM_PROFILE_FILE="$1/$b.profraw" "$1/$b" || return 1
    echo "$1/$b" >>"$1/objects.txt"
  done
  "$tools/llvm-profdata" merge -sparse -o "$1/two.profdata" "$1/first.profraw" "$1/second.profraw" &&
    "$tools/llvm-cov" export -format=lcov -instr-profile "$1/two.profdata" \
      "$1/first" -object "$1/second" >"$1/together.lcov"
}
reached='^FNDA:1,.*5small5small$'
lost=
for i in $(seq 40); do
  two_binaries "$work/two-$i" >"$work/two.log" 2>&1 || {
    cat "$work/two.log"
    echo "cover-red: an inlined function: the two binaries did not build and run" >&2
    exit 1
  }
  grep -q "$reached" "$work/two-$i/together.lcov" || {
    lost=$work/two-$i
    break
  }
done
[ -n "$lost" ] || {
  echo "cover-red: an inlined function: one export of both binaries never loses its count, so this shows nothing" >&2
  exit 1
}
sh scripts/cover.sh exported "$lost/two.profdata" "$lost/objects.txt" "$lost/each.lcov" || exit 1
grep -q "$reached" "$lost/each.lcov" || {
  echo "cover-red: an inlined function: its count is not in the report" >&2
  exit 1
}
grep -q '^FNDA:1,.*5first4main$' "$lost/each.lcov" || {
  echo "cover-red: an inlined function: the first binary's counts are not in the report" >&2
  exit 1
}
echo "cover-red: an inlined function: counted"

# scripts/cover.py alone, over lcov files made by hand.
py() {
  name=$1 words=$2
  status=0
  out=$(python3 scripts/cover.py . "$work/in.lcov" "$work/out.txt" 2>&1) || status=$?
  if [ "$status" -ne 2 ] || ! printf '%s\n' "$out" | tail -n 1 | grep -qF "$words"; then
    printf '%s\n' "$out" | tail -n 5
    echo "cover-red: $name: exit $status, and the last line is to say: $words" >&2
    exit 1
  fi
  echo "cover-red: $name: red"
}
printf 'SF:%s/tests/db.rs\nDA:1,1\nend_of_record\n' "$PWD" >"$work/in.lcov"
py "no source" "has no record of a source under"
# Two lines of src/index.rs that are code: a comment's line or a closing
# brace's is no line of the count.
lines=$(python3 -c '
import sys
sys.path.insert(0, "scripts")
import cover
src = open("src/index.rs", encoding="utf-8").read()
code = cover.blank(src).split("\n")
where = cover.scan(src)
got = [n for n in range(1, len(code) + 1) if where[n][0] and not where[n][1] and not cover.NO_CODE.fullmatch(code[n - 1])]
print(got[0], got[1])')
a=${lines% *} b=${lines#* }
printf 'SF:%s/src/index.rs\nDA:%s,0\nDA:%s,0\nend_of_record\n' "$PWD" "$a" "$b" >"$work/in.lcov"
py "a file never run" "no line of src/index.rs was reached"
printf 'SF:%s/src/index.rs\nDA:%s,1\nDA:999999,0\nend_of_record\n' "$PWD" "$a" >"$work/in.lcov"
py "another tree" "past its end"

# The engine's parts are one module: a function of any part is under
# `src/db.rs`, one in two parts is one row, and the tests' modules, which only
# a test build compiles, are no part of the count.
python3 - "$work" <<'EOF'
import os, sys
sys.path.insert(0, "scripts")
import cover

root = os.path.join(os.path.realpath(sys.argv[1]), "parts")
os.makedirs(os.path.join(root, "src/db/tests"))
for path, text in {
    "src/db.rs": 'use x;\n// The engine, by part.\nmod a;\nmod b;\n\nuse a::*;\nmod c;\nfn root() {\n    1;\n}\n#[cfg(test)]\n#[path = "db/tests/t.rs"]\nmod t;\n',
    "src/db/a.rs": "impl Db {\n    fn f() {\n        1;\n    }\n}\n",
    "src/db/b.rs": "impl Db {\n    fn f() {\n        1;\n        2;\n    }\n}\n",
    "src/db/c.rs": "fn g() {\n    1;\n    2;\n}\n",
    "src/db/tests/t.rs": "fn t() {\n    1;\n}\n",
}.items():
    with open(os.path.join(root, path), "w") as f:
        f.write(text)
lcov = os.path.join(root, "in.lcov")
with open(lcov, "w") as f:
    for rel, lines in {
        "src/db.rs": {9: 1}, "src/db/a.rs": {2: 1, 3: 0}, "src/db/b.rs": {2: 1, 3: 0, 4: 0},
        "src/db/c.rs": {2: 1, 3: 0}, "src/db/tests/t.rs": {2: 0},
    }.items():
        f.write(f"SF:{root}/{rel}\n" + "".join(f"DA:{n},{c}\n" for n, c in lines.items()) + "end_of_record\n")
rows, _ = cover.report(root, lcov)
want = [("src/db.rs", "impl Db::fn f", 3, 5, "a.rs:3 b.rs:3-4"), ("src/db/c.rs", "fn g", 1, 2, "3")]
if rows != want:
    print(f"cover-red: the engine's parts: {rows}, not {want}", file=sys.stderr)
    sys.exit(1)
print("cover-red: the engine's parts: one module")
EOF

python3 - <<'EOF'
import sys
sys.path.insert(0, "scripts")
import cover

src = '''\
pub struct S;
impl<T: Clone> Tr for S<T>
where
    T: Copy,
{
    pub(crate) fn a(
        &self,
        x: u8,
    ) -> u8 {
        let s = "} fn no() {"; // } fn no() {
        #[cfg(test)]
        if x > 0 {
            hook();
        }
        #[cfg(all(test, target_os = "linux"))]
        hook2(|| {
            1
        });
        let f = |y: u8| {
            y + 1
        };
        f(x)
    }
    #[cfg(test)]
    fn seam() {
        1;
    }
    #[cfg(any(test, feature = "x"))]
    fn kept() {}
}
macro_rules! m {
    ($a:expr) => {
        $a
    };
}
#[cfg(test)]
mod tests {
    fn t() {}
}
fn last<'a>(c: char) -> bool {
    c == '{' || c == '\\''
}
'''
w = cover.scan(src)
A = ("impl<T:Clone>Tr for S<T>", "fn a")
want = {
    1: ((), False),
    6: (A, False), 8: (A, False), 10: (A, False),
    11: (A, True), 13: (A, True), 14: (A, True),
    15: (A, True), 17: (A, True), 18: (A, True),
    20: (A, False), 22: (A, False), 23: (A, False),
    24: (("impl<T:Clone>Tr for S<T>",), True),
    26: (("impl<T:Clone>Tr for S<T>", "fn seam"), True),
    29: (("impl<T:Clone>Tr for S<T>", "fn kept"), False),
    33: (("macro m",), False),
    37: (("mod tests",), True), 38: (("mod tests", "fn t"), True),
    40: (("fn last",), False), 41: (("fn last",), False),
}
bad = [(ln, w[ln], v) for ln, v in want.items() if w[ln] != v]
for ln, got, v in bad:
    print(f"cover-red: the source reader: line {ln} is {got}, not {v}", file=sys.stderr)
if bad:
    sys.exit(1)
for broken in ("fn a() {", "fn a() { } }", 'fn a() { "'):
    try:
        cover.scan(broken)
    except cover.Unreadable:
        continue
    print(f"cover-red: the source reader read {broken!r} as whole", file=sys.stderr)
    sys.exit(1)
print("cover-red: the source reader: held to its fixture")

# The list's hold. Two lines of code in one function of src/index.rs, a
# line of closing braces after them, and counts for them made by hand.
import contextlib, io, os, re, tempfile

rel = "src/index.rs"
src = open(rel, encoding="utf-8").read()
code = cover.blank(src).split("\n")
where = cover.scan(src)
by_fn = {}
for ln in range(1, len(code) + 1):
    names, test = where[ln]
    if names and names[-1].startswith("fn ") and not test and not cover.NO_CODE.fullmatch(code[ln - 1]):
        by_fn.setdefault(names, []).append(ln)
names, lines = next((n, l) for n, l in sorted(by_fn.items(), key=lambda kv: kv[1][0]) if len(l) >= 3)
a, b, c = lines[:3]
brace = next(ln for ln in range(c, len(code) + 1) if where[ln][0] == names and re.fullmatch(r"\s*}\s*", code[ln - 1]))
fn = "::".join(names)
work = tempfile.mkdtemp()


def run(counts, rows, relist=False):
    """cover.py's exit and last line over `counts` (line: count) and a list
    of `rows` (None: no list)."""
    lcov = os.path.join(work, "in.lcov")
    with open(lcov, "w") as f:
        f.write(f"SF:{os.path.abspath(rel)}\n")
        for ln, n in counts.items():
            f.write(f"DA:{ln},{n}\n")
        f.write("end_of_record\n")
    argv = ["cover.py"] + (["--relist"] if relist else []) + [".", lcov, os.path.join(work, "out.txt")]
    if rows is not None:
        held = os.path.join(work, "list.txt")
        if not relist:
            with open(held, "w") as f:
                f.write("# a list\n" + "".join(r + "\n" for r in rows))
        argv.append(held)
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        status = cover.main(argv)
    return status, out.getvalue().strip().split("\n")


def hold(name, got, status, words, also=None):
    if got[0] != status or words not in got[1][-1] or (also and not any(also in l for l in got[1])):
        print(f"cover-red: the list: {name}: exit {got[0]} and {got[1][-3:]}, not exit {status} and `{words}`", file=sys.stderr)
        sys.exit(1)
    print(f"cover-red: the list: {name}: held")


two = {a: 0, b: 0, c: 7}
row = lambda n, kind="untested", why="": "\t".join([rel, fn, str(n), kind, why]).rstrip("\t")
hold("its rows", run(two, [row(2)]), 0, "cover: green: 2 lines unreached of 3")
hold("a count past its row", run(two, [row(1)]), 1, "cover: RED: 1 functions", f"{fn}: 2 unreached, its row says 1")
hold("no row", run(two, []), 1, "cover: RED: 1 functions", f"{fn}: 2 unreached and no row")
hold("a row past its count", run(two, [row(3)]), 0, "1 rows can go down", f"can go down: {rel}\t{fn}: 3 -> 2")
hold("a row of nothing unreached", run({a: 1, b: 1, c: 1}, [row(3)]), 0, "1 rows can go down", "3 -> 0 (the row can go)")
hold("closing braces", run({a: 0, b: 0, c: 7, brace: 0}, [row(2)]), 0, "cover: green: 2 lines unreached of 3")
hold("a race row's count beside it", run(two, [row(3, "race", "two runs")]), 0, "1 rows can go down", f"race: {rel}\t{fn}: 2 this run, its row 3")
hold("a race row past its largest", run(two, [row(1, "race", "two runs")]), 1, "cover: RED: 1 functions", f"race: {rel}\t{fn}: 2 this run, its row 1")
hold("a row twice", run(two, [row(2), row(2)]), 2, "could not read the profile")
hold("a count that is none", run(two, [row(2).replace("\t2\t", "\tmany\t")]), 2, "could not read the profile")
with contextlib.redirect_stdout(io.StringIO()) as said:
    st = cover.main(["cover.py", ".", os.path.join(work, "in.lcov"), os.path.join(work, "out.txt"), os.path.join(work, "none.txt")])
hold("a list that is not there", (st, said.getvalue().strip().split("\n")), 2, "could not read the profile")
# The list made again keeps a row's kind and reason, and is then held.
with open(os.path.join(work, "list.txt"), "w") as f:
    f.write(row(9, "failure", "a reason kept") + "\n")
st, _ = run(two, [], relist=True)
kept = open(os.path.join(work, "list.txt")).read()
if st != 0 or row(2, "failure", "a reason kept") + "\n" not in kept:
    print(f"cover-red: the list: made again: exit {st} and {kept[-200:]!r}", file=sys.stderr)
    sys.exit(1)
print("cover-red: the list: made again: held")
import shutil

shutil.rmtree(work)
EOF

echo "cover-red: every case red"
