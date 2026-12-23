#!/bin/sh
# The shared table's concurrency tests under ThreadSanitizer: the lib's
# `db::shared_table` and tests/share.rs and tests/shared.rs, with the
# standard library rebuilt under the sanitizer, run by the `tsan` group of
# scripts/check.sh.
#
#   sh scripts/tsan.sh            # prints `tsan: ok (...)`
#   sh scripts/tsan.sh --install  # installs the pinned nightly and stops
#
# The sequence lock's copies (`racy_copy_out`, `racy_copy_in`) are atomic
# on both sides, and a plain copy at any of them is a data race that every
# test passes, since a torn copy is thrown away: only the sanitizer sees it.
# The verdict is every report the sanitizer makes but a thread leak, which
# is off (`report_thread_leaks=0`): the store's threads outlive a test,
# which is not memory unsafety. A data race and a use after free have titles
# of their own, the tests print `ok` past either, and either fails. It fails
# too where a target's tests fail, where a target ran no test or printed no
# result ("did not run" is a failure, not a pass), and where cargo failed
# and the log holds no report to say why.
#
# The red inputs first, in a copy of the tree: the lean read's copy made a
# plain one again, whose lean test has to report a race at that read, and a
# test that reads a box another thread freed, which has to be reported as
# that, or the run has shown nothing about the tree. The copy stands under
# target/tsan, so cargo reads the configuration the tree's builds read, and
# is removed at the end.
#
# Needs a nightly toolchain with its sources (`-Zsanitizer`, `-Zbuild-std`),
# where alone the sanitizer is, so this group alone runs outside
# rust-toolchain.toml: the nightly named by NIGHTLY below, its one
# definition, which `--install` installs (CI's tsan job calls it) and which
# a run without it refuses, saying how to get it. Moving it is one commit,
# with this group run whole on the new one.
#
# The x86-64 build copies a shared table's values in assembly
# (`copy_bytewise`), which the sanitizer cannot see, so the group builds
# with `--cfg supdb_tsan`, under which the copies are the atomics it does
# see (`racy_copy_out_seen`, `racy_copy_in_seen`).
set -u
NIGHTLY=nightly-2026-11-29
root="$(cd "$(dirname "$0")/.." && pwd -P)"
fail() {
  echo "tsan: $*" >&2
  exit 1
}
host=x86_64-unknown-linux-gnu
[ "$(uname -m)" = x86_64 ] && [ "$(uname -s)" = Linux ] || fail "x86-64 Linux only"
command -v rustup >/dev/null 2>&1 || fail "did not run: no rustup (https://rustup.rs)"
if [ "${1:-}" = --install ]; then
  rustup toolchain install "$NIGHTLY" --profile minimal --component rust-src ||
    fail "rustup could not install $NIGHTLY"
  echo "tsan: $NIGHTLY installed: $(rustc +"$NIGHTLY" --version)"
  exit 0
fi
[ $# -eq 0 ] || fail "usage: sh scripts/tsan.sh [--install]"
# A `+toolchain` rustup does not have it installs unasked, without the
# sources; a check installs nothing.
export RUSTUP_AUTO_INSTALL=0
rustup toolchain list | grep -q "^$NIGHTLY-" ||
  fail "did not run: no $NIGHTLY toolchain (sh scripts/tsan.sh --install)"
src=$(rustc +"$NIGHTLY" --print sysroot)/lib/rustlib/src/rust/library
[ -d "$src" ] || fail "did not run: $NIGHTLY has no rust-src (sh scripts/tsan.sh --install)"
work="$root/target/tsan"
mkdir -p "$work" || fail "no target/tsan"
copy="$(mktemp -d "$work/red.XXXXXX")" || fail "no temporary directory"
trap 'rm -rf "$copy"' EXIT
trap 'exit 130' INT TERM
export RUSTFLAGS="-Zsanitizer=thread -Cforce-frame-pointers=yes --cfg supdb_tsan"
export RUSTDOCFLAGS="-Zsanitizer=thread"
export TSAN_OPTIONS="halt_on_error=0 report_signal_unsafe=0 second_deadlock_stack=1 report_thread_leaks=0"
unset RUSTUP_TOOLCHAIN

# run DIR NAME SELECT [FILTER...]: one target's tests under the sanitizer in
# DIR, the log to $work/NAME.log, and `REPORTS PASSED` on stdout; a
# failure where the target printed no result, ran no test or failed one, or
# where cargo failed with nothing reported.
run() {
  d=$1; name=$2; shift 2
  log="$work/$name.log"
  # The copy and the tree a target directory each: with one, cargo took
  # the red copy's build of the crate for the tree's.
  side=tree
  [ "$d" = "$copy" ] && side=red
  (cd "$d" && CARGO_TARGET_DIR="$work/target-$side" cargo +"$NIGHTLY" test -Zbuild-std --target $host --profile checked "$@" \
    --test-threads=2 > "$log" 2>&1)
  st=$?
  res=$(grep -m1 '^test result' "$log") || fail "$name: did not run (no test result; $log)"
  case "$res" in
    "test result: ok. 0 passed;"*) fail "$name: ran no test ($res)" ;;
    "test result: ok."*) ;;
    *) fail "$name: its tests failed ($res; $log)" ;;
  esac
  reports=$(grep -c '^WARNING: ThreadSanitizer: ' "$log")
  [ "$reports" -gt 0 ] || [ "$st" = 0 ] || fail "$name: cargo exited $st and the log holds no report ($log)"
  passed=$(printf '%s\n' "$res" | sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p')
  echo "$reports $passed"
}

# 1. The red inputs, in a copy of the tree: the lean read's copy plain again,
# and a read of what another thread freed.
cp -R "$root/src" "$root/tests" "$root/examples" "$root/Cargo.toml" "$root/Cargo.lock" "$copy/" ||
  fail "copy"
python3 "$root/scripts/edit.py" "$copy/src/db.rs" \
  "unsafe { racy_copy_out(src, buf.as_mut_ptr() as *mut u8, len) }" \
  "unsafe { std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr() as *mut u8, len) }" ||
  fail "the red input's edit did not apply"
cat >> "$copy/tests/shared.rs" <<'EOF' || fail "the second red input was not written"

/// A box read by one thread after another freed it: a relaxed flag puts the
/// read last and orders nothing.
#[test]
fn a_box_is_read_after_another_thread_freed_it() {
    let b = Box::new(7u64);
    let at = &*b as *const u64 as usize;
    static FREED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let free = std::thread::spawn(move || {
        drop(b);
        FREED.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let read = std::thread::spawn(move || {
        while !FREED.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::yield_now();
        }
        std::hint::black_box(unsafe { std::ptr::read_volatile(at as *const u64) });
    });
    free.join().unwrap();
    read.join().unwrap();
}
EOF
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
out=$(run "$copy" red-freed --test shared -- --exact a_box_is_read_after_another_thread_freed_it) || exit 1
# shellcheck disable=SC2086
set -- $out
[ "$1" -gt 0 ] || fail "the red input: a read of a freed box was not reported"
grep -q '^WARNING: ThreadSanitizer: heap-use-after-free' "$work/red-freed.log" ||
  fail "the red input's report is not of a use after free ($work/red-freed.log)"
echo "tsan: the red input reports a read of a freed box"

# 2. The tree.
summary=""
for t in "lib --lib db::shared_table" "share --test share" "shared --test shared"; do
  # shellcheck disable=SC2086
  set -- $t
  name=$1; shift
  out=$(run "$root" "$name" "$@" --) || exit 1
  # shellcheck disable=SC2086
  set -- $out
  [ "$1" = 0 ] || fail "$name: $1 reports ($work/$name.log): $(grep -m1 '^WARNING: ThreadSanitizer: ' "$work/$name.log")"
  summary="$summary $name $2 passed,"
done
echo "tsan: ok (no report:${summary%,})"
