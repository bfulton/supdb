#!/bin/sh
# The engine's tests under ThreadSanitizer: every test binary the crate has
# but the ones named below with their reasons (scripts/sanbins.py, which a new
# file of tests joins by being there), with the standard library rebuilt under
# the sanitizer, run by the `tsan` group of scripts/check.sh.
#
#   sh scripts/tsan.sh            # prints `tsan: ok (...)`
#   SAN_ONLY="settle share" sh scripts/tsan.sh   # those alone, by hand
#   sh scripts/tsan.sh --install  # installs the pinned nightly and stops
#   sh scripts/tsan.sh --nightly  # prints its name (scripts/asan.sh)
#
# The sequence lock's copies (`racy_copy_out`, `racy_copy_in`) are atomic
# on both sides, and a plain copy at any of them is a data race that every
# test passes, since a torn copy is thrown away: only the sanitizer sees it.
# The verdict is the data races the sanitizer reports: a thread that outlives
# a test is no race, and is not reported. It fails where a binary reports a
# race, where its tests fail, and where it ran no test or printed no result
# ("did not run" is a failure, not a pass).
#
# The red input first: a copy of the tree with the lean read's copy made a
# plain one again, whose lean test has to report a race at that read, or
# the run has shown nothing about the tree. The copy stands under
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
[ $# -eq 0 ] || [ "$*" = --nightly ] || fail "usage: sh scripts/tsan.sh [--install | --nightly]"
# A `+toolchain` rustup does not have it installs unasked, without the
# sources; a check installs nothing.
export RUSTUP_AUTO_INSTALL=0
rustup toolchain list | grep -q "^$NIGHTLY-" ||
  fail "did not run: no $NIGHTLY toolchain (sh scripts/tsan.sh --install)"
src=$(rustc +"$NIGHTLY" --print sysroot)/lib/rustlib/src/rust/library
[ -d "$src" ] || fail "did not run: $NIGHTLY has no rust-src (sh scripts/tsan.sh --install)"
if [ "${1:-}" = --nightly ]; then
  echo "$NIGHTLY"
  exit 0
fi
work="$root/target/tsan"
mkdir -p "$work" || fail "no target/tsan"
copy="$(mktemp -d "$work/red.XXXXXX")" || fail "no temporary directory"
trap 'rm -rf "$copy"' EXIT
trap 'exit 130' INT TERM
export RUSTFLAGS="-Zsanitizer=thread -Cforce-frame-pointers=yes --cfg supdb_tsan"
export RUSTDOCFLAGS="-Zsanitizer=thread"
export TSAN_OPTIONS="halt_on_error=0 report_signal_unsafe=0 second_deadlock_stack=1 report_thread_leaks=0 exitcode=0 allocator_may_return_null=1"
unset RUSTUP_TOOLCHAIN

# 1. The red input: the lean read's copy plain again, in a copy of the tree.
cp -R "$root/src" "$root/tests" "$root/examples" "$root/Cargo.toml" "$root/Cargo.lock" "$copy/" ||
  fail "copy"
python3 "$root/scripts/edit.py" "$copy/src/db.rs" \
  "unsafe { racy_copy_out(src, buf.as_mut_ptr() as *mut u8, len) }" \
  "unsafe { std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr() as *mut u8, len) }" ||
  fail "the red input's edit did not apply"
red="$work/red.log"
(cd "$copy" && CARGO_TARGET_DIR="$work/target-red" cargo +"$NIGHTLY" test -Zbuild-std --target $host \
  --profile checked --lib -- --exact --test-threads=2 \
  db::shared_table::readers_read_lean_values_writers_overwrite_lean_and_no_read_is_torn > "$red" 2>&1)
grep -q '^test result: ok\. 1 passed;' "$red" || fail "the red input did not run ($red)"
races=$(grep -c '^WARNING: ThreadSanitizer: data race' "$red")
[ "$races" -gt 0 ] || fail "the red input: a plain lean read reported no race"
# Each report, from its warning to its summary, read whole: the writer's
# stack comes first and the read it raced after it.
named=$(awk '/^WARNING: ThreadSanitizer: data race/ { b = 1 }
  b && /MemTable>::lean_read/ { n++; b = 0 }
  /^SUMMARY/ { b = 0 }
  END { print n + 0 }' "$red")
[ "$named" -gt 0 ] || fail "the red input's races do not name the lean read"
echo "tsan: the red input reports $races data races at the plain lean read"

# 2. The tree. A target directory of its own: with one for both, cargo took
# the red copy's build of the crate for the tree's.
cd "$root" || exit 1
CARGO_TARGET_DIR="$work/target-tree" cargo +"$NIGHTLY" test -Zbuild-std --target $host \
  --profile checked --features cipher --tests --no-run --message-format=json \
  > "$work/build.json" || fail "the build failed"
litmus="it counts how often the processor reorders two threads, which the sanitizer's own work hides"
trim="it waits for a trim of the C library's allocator, and the sanitizer has its own"
cuts="it opens a store at every step of a run, one after another, and does not end in half an hour"
long="it does not end in a quarter hour, and tests/fuzz.rs reads the same forms"
# What only the fuzz reads: the forms and the options varied.
export ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_ZPAGES=1
python3 scripts/sanbins.py tsan "WARNING: ThreadSanitizer: data race" "$work/logs" \
  "source=it reads the tree's text and runs nothing of the engine" \
  "keydump=it reads its own core, and finds a key in the sanitizer's shadow of it" \
  "lib::db::*litmus::*=$litmus" \
  "lib::db::pager::tests::pairs::*=$litmus" \
  "lib::db::room_order::*=$litmus" \
  "resident=it measures what the allocator's trim returns, and the sanitizer has its own allocator" \
  "db::a_cache_kept_to_fit_gives_the_allocator_back*=$trim" \
  "db::the_segment_work_goes_on_while_a_trim_is_in_progress=$trim" \
  "alloc_peaks=its one test is run by name alone" \
  "power=$cuts" "everysync=$cuts" "zpages=$long" \
  "durable::every_honest_power_cut*=$cuts" \
  "durable::damage_to_a_paged_log*=$cuts" \
  < "$work/build.json"
