#!/bin/sh
# The cover group's verdict held to failing where it must, over a run's own
# directory (scripts/cover.sh calls this after the tests and before its
# report): a report that has not said "could not read" of counts that are
# missing or wrong has earned no "lines unreached" of the run's.
#
#   sh scripts/cover-red.sh DIR      # DIR: a run's, with raw/ and objects.txt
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
# and of scripts/cover.py alone, each exit 2:
#   no source          an lcov file with no record under src/
#   a file never run   an lcov file in which no line of a source was reached
#   another tree       an lcov file counting a line past a source's end
# and the reader of the source held to a fixture: a test attribute's item,
# statement and module are no lines of the engine's, and a line is named by
# the items it lies in.
set -eu
cd "$(dirname "$0")/.."

dir=${1:?the run directory}
[ -d "$dir/raw" ] && [ -s "$dir/objects.txt" ] || {
  echo "cover-red: $dir is no run's directory" >&2
  exit 2
}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# A copy of the run's directory by links, for a case to damage.
fresh() {
  rm -rf "$work/case"
  mkdir -p "$work/case/raw"
  for f in "$dir"/raw/*.profraw; do
    ln -s "$f" "$work/case/raw/"
  done
  cp "$dir/objects.txt" "$work/case/objects.txt"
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
readlink -f /bin/sh >"$work/case/objects.txt"
red "another build's" "left no counts"

fresh
sed '$d' "$dir/objects.txt" >"$work/case/objects.txt"
red "a stranger's" "the counts of a binary the run does not name"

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
printf 'SF:%s/src/index.rs\nDA:1,0\nDA:2,0\nend_of_record\n' "$PWD" >"$work/in.lcov"
py "a file never run" "no line of src/index.rs was reached"
printf 'SF:%s/src/index.rs\nDA:1,1\nDA:999999,0\nend_of_record\n' "$PWD" >"$work/in.lcov"
py "another tree" "past its end"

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
EOF

echo "cover-red: every case red"
