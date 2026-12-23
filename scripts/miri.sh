#!/bin/sh
# The tests of the key index, of the block decoder and of a segment's reads
# under Miri, which reads each access against the rules of the language and not
# against what the machine does with it: the `miri` group of scripts/check.sh.
#
#   sh scripts/miri.sh             # prints `miri: ok (...)`
#   sh scripts/miri.sh --install   # Miri, for the nightly it runs on
#   sh scripts/miri.sh --list      # the tests it runs
#
# The tests are those of each module of src/ in which one has a case for Miri
# (`cfg!(miri)`), so a module joins by having one, and those of NAMED below.
# Each is a process of its own, as many at once as there are processors: one
# that Miri stops ends its process, and the others have their verdicts still.
# It fails where a test does not end `ok`, by Miri's word, by its own failure
# or by its minutes (LIMIT), and where there is none to run.
#
# Miri runs no file mapping and few system calls, so no store is opened under
# it: the sanitizers are for those (scripts/asan.sh, scripts/tsan.sh).
#
# The red input first: a test, in a copy of the tree, that reads an index of
# bytes past its slice's end, which passes as a plain test and has to be
# stopped here, or the run has shown nothing about the tree.
#
# The nightly is scripts/tsan.sh's, whose one definition it is.
set -u
root="$(cd "$(dirname "$0")/.." && pwd -P)"
LIMIT=40
# A segment read where its bytes lie, at every alignment.
NAMED="blob::tests::a_segment_reads_wherever_its_bytes_lie"
fail() {
  echo "miri: $*" >&2
  exit 1
}
NIGHTLY=$(sh "$root/scripts/tsan.sh" --nightly) || exit 1
unset RUSTUP_TOOLCHAIN
if [ "${1:-}" = --install ]; then
  rustup component add --toolchain "$NIGHTLY" miri || fail "rustup could not install Miri for $NIGHTLY"
  exit 0
fi
export RUSTUP_AUTO_INSTALL=0
cargo +"$NIGHTLY" miri --version >/dev/null 2>&1 ||
  fail "did not run: no Miri for $NIGHTLY (sh scripts/miri.sh --install)"
# A test asks the clock and the environment.
export MIRIFLAGS="-Zmiri-disable-isolation"
# One test of the tree in the directory this stands in: a line of its verdict.
# What xargs starts below.
if [ "${1:-}" = --one ]; then
  name=$2 log=$3/$(echo "$2" | tr : _)
  timeout "${LIMIT}m" cargo +"$NIGHTLY" miri test --lib -- --exact "$name" >"$log" 2>&1
  st=$?
  if [ "$st" = 0 ] && grep -q '^test result: ok\. 1 passed' "$log"; then
    echo "ok $name"
  elif [ "$st" = 124 ]; then
    echo "past $LIMIT minutes: $name"
  else
    # In one write: several run at a time.
    printf '%s\n' "failed: $name: $(grep -m 1 -E '^(test .* \.\.\. )?error(\[|:)' "$log" || echo "exit $st") ($log)
$(python3 "$root/scripts/said.py" "$log" "error: Undefined Behavior: ")"
  fi
  exit 0
fi
work="$root/target/miri"
logs="$work/logs"
rm -rf "$logs"
mkdir -p "$logs" || fail "no target/miri"

# The tests of the tree in the directory this stands in, as libtest names them.
tests() {
  cargo +"$NIGHTLY" miri test --lib -- --list 2>"$logs/build" | sed -n 's/: test$//p' >"$logs/list"
  [ -s "$logs/list" ] || {
    python3 "$root/scripts/said.py" "$logs/build" >&2
    fail "did not run: the library's tests do not build"
  }
}
cd "$root" || exit 1
export CARGO_TARGET_DIR="$work/tree"
tests
: >"$logs/run"
# Not src/bytes.rs, whose case is the library's own: a flag Miri's open does
# not take (`store_open`). Its tests map files.
for f in $(grep -rl 'cfg!(miri)' src | grep -v -e '^src/db/tests/' -e '^src/bytes\.rs$' | LC_ALL=C sort); do
  module=$(echo "${f#src/}" | sed 's/\.rs$//; s,/,::,g')
  grep "^$module::" "$logs/list" >>"$logs/run" || fail "$f has a case for Miri and no test"
done
for t in $NAMED; do
  grep -x "$t" "$logs/list" >>"$logs/run" || fail "no test is named $t"
done
[ -s "$logs/run" ] || fail "did not run: no module has a case for Miri"
if [ "${1:-}" = --list ]; then
  cat "$logs/run"
  exit 0
fi
[ $# -eq 0 ] || fail "usage: sh scripts/miri.sh [--install | --list]"

# 1. The red input.
copy="$(mktemp -d "$work/red.XXXXXX")" || fail "no temporary directory"
trap 'rm -rf "$copy"' EXIT
trap 'exit 130' INT TERM
cp -R src tests examples Cargo.toml Cargo.lock "$copy/" || fail "copy"
cat >>"$copy/src/flatindex.rs" <<'RED'

#[cfg(test)]
mod red_for_miri {
    #[test]
    fn a_byte_past_the_end_is_read() {
        let bytes = vec![7u8; 5];
        let at = std::hint::black_box(5);
        std::hint::black_box(unsafe { std::ptr::read_volatile(bytes.as_ptr().add(at)) });
    }
}
RED
mkdir -p "$logs/red"
said=$(cd "$copy" && CARGO_TARGET_DIR="$work/red" sh "$root/scripts/miri.sh" --one \
  flatindex::red_for_miri::a_byte_past_the_end_is_read "$logs/red")
case "$said" in
  "failed: "*"Undefined Behavior: "*) echo "miri: the red input's read past an end is stopped" ;;
  *) fail "the red input: a read past an end was not stopped: $said" ;;
esac

# 2. The tree.
xargs -P "$(nproc)" -I{} sh scripts/miri.sh --one {} "$logs" <"$logs/run" | tee "$logs/said"
n=$(grep -c . "$logs/run")
ok=$(grep -c '^ok ' "$logs/said")
[ "$ok" = "$n" ] || fail "$ok of $n tests ended ok"
echo "miri: ok ($n tests)"
