#!/bin/sh
# The engine's tests under ThreadSanitizer: every test binary the crate has
# but the ones named below with their reasons (scripts/sanbins.py, which a new
# file of tests joins by being there), with the standard library rebuilt under
# the sanitizer, run by the `tsan` group of scripts/check.sh.
#
#   sh scripts/tsan.sh            # prints `tsan: ok (...)`
#   SAN_LEG="settle share" sh scripts/tsan.sh   # those alone, and no more built
#   sh scripts/tsan.sh --install  # installs the pinned nightly and stops
#   sh scripts/tsan.sh --nightly  # prints its name (scripts/asan.sh)
#
# The sequence lock's copies (`racy_copy_out`, `racy_copy_in`) are atomic
# on both sides, and a plain copy at any of them is a data race that every
# test passes, since a torn copy is thrown away: only the sanitizer sees it.
# The verdict is every report the sanitizer makes but a thread leak, which
# is off (`report_thread_leaks=0`): no thread of a store runs past its close
# or its drop, which the library's own tests hold, and what the sanitizer's
# word on leaks would add is open (ROADMAP.md). A data race and a use after free have titles
# of their own, the tests print `ok` past either, and either fails. It fails
# too where a binary's tests fail, where the sanitizer's own runtime does
# (scripts/sanbins.py), and where one ran no test or printed no
# result ("did not run" is a failure, not a pass).
#
# The red inputs first, in a copy of the tree: the lean read's copy made a
# plain one again, whose lean test has to report a race at that read, and a
# test that reads a box another thread freed, which has to be reported as
# that, or the run has shown nothing about the tree. The copy stands under
# target/tsan, so cargo reads the configuration the tree's builds read, and
# is removed at the end. Where SAN_LEG names what is run (scripts/sanbins.py)
# they run if it names `red`, as one of CI's legs does for all of them
# (.github/workflows/main.yml).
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
export TSAN_OPTIONS="halt_on_error=0 report_signal_unsafe=0 second_deadlock_stack=1 report_thread_leaks=0 allocator_may_return_null=1"
unset RUSTUP_TOOLCHAIN

# show LOG [REPORT]: what a log says of its failure (scripts/said.py), since a
# hosted machine's files go with it.
show() {
  python3 "$root/scripts/said.py" "$@" >&2
}

# run NAME SELECT [FILTER...]: one target's tests under the sanitizer in the
# copy, the log to $work/NAME.log, and `REPORTS PASSED` on stdout; a
# failure where the target printed no result, ran no test or failed one, or
# where cargo failed with nothing reported.
run() {
  name=$1; shift
  log="$work/$name.log"
  # The copy and the tree a target directory each: with one, cargo took
  # the red copy's build of the crate for the tree's.
  (cd "$copy" && CARGO_TARGET_DIR="$work/target-red" cargo +"$NIGHTLY" test -Zbuild-std --target $host --profile checked "$@" \
    --test-threads=2 > "$log" 2>&1)
  st=$?
  res=$(grep -m1 '^test result' "$log") || {
    show "$log"
    fail "$name: did not run (no test result; $log)"
  }
  case "$res" in
    "test result: ok. 0 passed;"*) fail "$name: ran no test ($res)" ;;
    "test result: ok."*) ;;
    *)
      show "$log"
      fail "$name: its tests failed ($res; $log)"
      ;;
  esac
  reports=$(grep -c '^WARNING: ThreadSanitizer: ' "$log")
  [ "$reports" -gt 0 ] || [ "$st" = 0 ] || {
    show "$log"
    fail "$name: cargo exited $st and the log holds no report ($log)"
  }
  passed=$(printf '%s\n' "$res" | sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p')
  echo "$reports $passed"
}

reds() {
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
out=$(run red --lib -- --exact \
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
out=$(run red-freed --test shared -- --exact a_box_is_read_after_another_thread_freed_it) || exit 1
# shellcheck disable=SC2086
set -- $out
[ "$1" -gt 0 ] || fail "the red input: a read of a freed box was not reported"
grep -q '^WARNING: ThreadSanitizer: heap-use-after-free' "$work/red-freed.log" || {
  show "$work/red-freed.log" "WARNING: ThreadSanitizer: "
  fail "the red input's report is not of a use after free ($work/red-freed.log)"
}
echo "tsan: the red input reports a read of a freed box"
}
case " ${SAN_LEG:-red} " in
*" red "*) reds ;;
*) echo "tsan: the red inputs are not run here, but where SAN_LEG names red (.github/workflows/main.yml)" ;;
esac

# 2. The tree: what is left out of it, and the rest built and run.
cd "$root" || exit 1
export TSAN_OPTIONS="$TSAN_OPTIONS exitcode=0"
litmus="it counts how often the processor reorders two threads, which the sanitizer's own work hides"
trim="it waits for a trim of the C library's allocator, and the sanitizer has its own"
cuts="it opens a store at every step of a run, one after another, and does not end in half an hour"
fork="the sanitizer ends a child forked beside threads where it starts one or lets go of one of its parent's"
long="it does not end in a quarter hour, and tests/fuzz.rs reads the same forms"
locked="it asks the kernel to lock its pages, and the sanitizer answers that call itself"
full="it uses up the mappings a process may have, and the sanitizer's runtime maps memory of its own as it runs"
heap="it asks which of the C library's heaps a block is of, and the sanitizer has its own allocator"
copied="it copies the process past every handler of a fork, and a lock of the sanitizer's that another thread holds is held in the copy for good"
set -- \
  "source=it reads the tree's text and runs nothing of the engine" \
  "keydump=it reads its own core, and finds a key in the sanitizer's shadow of it" \
  "lib::db::blocks::tests::a_block_the_kernel_will_not_unmap_gives_its_pages_back=$full" \
  "maplimit=$full" \
  "lib::bytes::tests::a_thread_that_finds_no_mapping_left_begins_by_the_spare=$full" \
  "lib::bytes::tests::a_started_threads_body_is_given_none_of_its_starters_heap=$heap" \
  "lib::db::*litmus::*=$litmus" \
  "lib::db::pager::tests::pairs::*=$litmus" \
  "lib::db::pager::tests::the_child_reads_through_a_cache_of_locked_pages=$locked" \
  "lib::db::pager::tests::a_process_that_locks_its_memory_gets_the_caches_back=$locked" \
  "lib::db::room_order::*=$litmus" \
  "lib::db::vault::tests::a_state_resumed_twice_seals_under_nonces_of_its_own=$copied" \
  "lib::db::threading::a_forked_childs_drop_waits_for_no_lock_held_at_the_fork=$fork" \
  "lib::db::threading::a_forked_childs_drop_waits_for_no_lock_over_a_landed_run=$fork" \
  "lib::db::threading::a_forked_childs_close_waits_for_no_lock_over_its_failures=$fork" \
  "lib::db::threading::a_forked_child_frees_nothing_its_parent_had_replaced=$fork" \
  "lib::db::threading::a_forked_childs_drop_leaves_the_memo_and_a_handed_table=$fork" \
  "lib::db::threading::a_forked_childs_store_waits_for_no_piece_of_a_run=$fork" \
  "resident=it measures what the allocator's trim returns, and the sanitizer has its own allocator" \
  "handle_memos=its bound is on the process's anonymous bytes, which hold the sanitizer's own memory" \
  "trims=$trim" \
  "lock::a_forked_childs_copy_of_a_store_is_refused_and_takes_nothing_of_its_parents=$fork" \
  "lock::a_forked_child_opens_a_store_its_parent_has_closed=$fork" \
  "lock::a_forked_child_keeps_stores_beside_its_parents_handle_on_a_closed_one=$fork" \
  "power=$cuts" "everysync=$cuts" "zpages=$long" \
  "durable::every_honest_power_cut*=$cuts" \
  "durable::damage_to_a_paged_log*=$cuts"
what=$(python3 scripts/sanbins.py --build "$@") || fail "no test binary to build"
# A target directory of its own: with one for both, cargo took the red copy's
# build of the crate for the tree's.
# shellcheck disable=SC2086
CARGO_TARGET_DIR="$work/target-tree" cargo +"$NIGHTLY" test -Zbuild-std --target $host \
  --profile checked --features cipher $what --no-run --message-format=json \
  > "$work/build.json" || fail "the build failed"
# What only the fuzz reads: the forms and the options varied.
export ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_ZPAGES=1
python3 scripts/sanbins.py tsan "WARNING: ThreadSanitizer: " "$work/logs" "$@" < "$work/build.json"
