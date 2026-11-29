#!/bin/sh
# The shared table's concurrency tests under ThreadSanitizer: the lib's
# `db::shared_table` and tests/share.rs and tests/shared.rs, with the
# standard library rebuilt under the sanitizer, run by the `tsan` group of
# scripts/check.sh.
#
#   sh scripts/tsan.sh        # prints `tsan: ok (...)`
#
# The sequence lock's copies (`racy_copy_out`, `racy_copy_in`) are atomic
# on both sides, and a plain copy at any of them is a data race that every
# test passes, since a torn copy is thrown away: only the sanitizer sees it.
# The verdict is the data races the sanitizer reports, not cargo's exit,
# which is 101 for a thread leak too (the store's threads outliving a test,
# not memory unsafety). It fails where a target reports a race, where a
# target's tests fail, and where a target ran no test or printed no result
# ("did not run" is a failure, not a pass).
#
# The red input first: a copy of the tree with the lean read's copy made a
# plain one again, whose lean test has to report a race at that read, or
# the run has shown nothing about the tree. The copy stands under
# target/tsan, so cargo reads the configuration the tree's builds read, and
# is removed at the end.
#
# Needs a nightly toolchain with its sources (`-Zsanitizer`, `-Zbuild-std`):
# `rustup toolchain install nightly --profile minimal -c rust-src`. The
# sanitizer exists only there, so this group alone runs outside
# rust-toolchain.toml. A host without it fails, saying so.
set -u
root="$(cd "$(dirname "$0")/.." && pwd -P)"
fail() {
  echo "tsan: $*" >&2
  exit 1
}
host=x86_64-unknown-linux-gnu
[ "$(uname -m)" = x86_64 ] && [ "$(uname -s)" = Linux ] || fail "x86-64 Linux only"
cargo +nightly --version >/dev/null 2>&1 ||
  fail "did not run: no nightly toolchain (rustup toolchain install nightly --profile minimal -c rust-src)"
src=$(rustc +nightly --print sysroot)/lib/rustlib/src/rust/library
[ -d "$src" ] || fail "did not run: the nightly has no rust-src (rustup component add rust-src --toolchain nightly)"
work="$root/target/tsan"
mkdir -p "$work" || fail "no target/tsan"
copy="$(mktemp -d "$work/red.XXXXXX")" || fail "no temporary directory"
trap 'rm -rf "$copy"' EXIT
trap 'exit 130' INT TERM
export RUSTFLAGS="-Zsanitizer=thread -Cforce-frame-pointers=yes"
export RUSTDOCFLAGS="-Zsanitizer=thread"
export TSAN_OPTIONS="halt_on_error=0 report_signal_unsafe=0 second_deadlock_stack=1"
unset RUSTUP_TOOLCHAIN

# run DIR NAME SELECT [FILTER...]: one target's tests under the sanitizer in
# DIR, the log to $work/NAME.log, and `RACES PASSED` on stdout; a failure
# where the target printed no result, ran no test or failed one.
run() {
  d=$1; name=$2; shift 2
  log="$work/$name.log"
  # The copy and the tree a target directory each: with one, cargo took
  # the red copy's build of the crate for the tree's.
  side=tree
  [ "$d" = "$copy" ] && side=red
  (cd "$d" && CARGO_TARGET_DIR="$work/target-$side" cargo +nightly test -Zbuild-std --target $host --profile checked "$@" \
    --test-threads=2 > "$log" 2>&1)
  res=$(grep -m1 '^test result' "$log") || fail "$name: did not run (no test result; $log)"
  case "$res" in
    "test result: ok. 0 passed;"*) fail "$name: ran no test ($res)" ;;
    "test result: ok."*) ;;
    *) fail "$name: its tests failed ($res; $log)" ;;
  esac
  races=$(grep -c '^WARNING: ThreadSanitizer: data race' "$log")
  passed=$(printf '%s\n' "$res" | sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p')
  echo "$races $passed"
}

# 1. The red input: the lean read's copy plain again, in a copy of the tree.
cp -R "$root/src" "$root/tests" "$root/examples" "$root/Cargo.toml" "$root/Cargo.lock" "$copy/" ||
  fail "copy"
python3 - "$copy/src/db.rs" <<'PY' || fail "the red input's edit did not apply"
import sys
p = sys.argv[1]
s = open(p).read()
a = "unsafe { racy_copy_out(src, buf.as_mut_ptr() as *mut u8, len) }"
b = "unsafe { std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr() as *mut u8, len) }"
if s.count(a) != 1:
    sys.exit("tsan: %d copies of the lean read's copy" % s.count(a))
open(p, "w").write(s.replace(a, b))
PY
# The assignment carries the substitution's status, where `set --` would not.
out=$(run "$copy" red --lib -- --exact \
  db::shared_table::readers_read_lean_values_writers_overwrite_lean_and_no_read_is_torn) || exit 1
# shellcheck disable=SC2086
set -- $out
[ "$1" -gt 0 ] || fail "the red input: a plain lean read reported no race"
# Each report, from its warning to its summary, read whole: the writer's
# stack comes first and the read it raced after it.
named=$(awk '/^WARNING: ThreadSanitizer: data race/ { b = 1 }
  b && /MemTable>::lean_read/ { n++; b = 0 }
  /^SUMMARY/ { b = 0 }
  END { print n + 0 }' "$work/red.log")
[ "$named" -gt 0 ] || fail "the red input's races do not name the lean read"
echo "tsan: the red input reports $1 data races at the plain lean read"

# 2. The tree.
summary=""
for t in "lib --lib db::shared_table" "share --test share" "shared --test shared"; do
  # shellcheck disable=SC2086
  set -- $t
  name=$1; shift
  out=$(run "$root" "$name" "$@" --) || exit 1
  # shellcheck disable=SC2086
  set -- $out
  [ "$1" = 0 ] || fail "$name: $1 data races ($work/$name.log)"
  summary="$summary $name $2 passed,"
done
echo "tsan: ok (no data race:${summary%,})"
