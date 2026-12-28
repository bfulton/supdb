#!/bin/sh
# The engine's tests under AddressSanitizer: every test binary the crate has
# but the ones named below with their reasons (scripts/sanbins.py, which a new
# file of tests joins by being there), run by the `asan` group of
# scripts/check.sh.
#
#   sh scripts/asan.sh                    # prints `asan: ok (...)`
#   SAN_LEG="settle db" sh scripts/asan.sh   # those alone, and no more built
#
# The engine frees what a reader may still hold only past every pin, and a
# read of freed memory passes a test wherever the bytes are still what they
# were: the sanitizer keeps freed memory apart and reports the read. It fails
# by a report, by a failure of the sanitizer's own runtime, by a test that
# fails, and by a binary that ran none.
#
# The red input first: a small program, built with the same flags, that reads
# a box after freeing it. It has to be reported, or the run has shown nothing
# about the tree. It takes a moment, and runs whatever SAN_LEG names
# (scripts/sanbins.py).
#
# What the engine maps for itself (`db::blocks`) is no allocation of the
# heap's, and a read past its end or after its unmapping is the kernel's to
# refuse and not the sanitizer's to see.
#
# The nightly is scripts/tsan.sh's, `--install`ed by it: a sanitizer is a
# nightly's alone.
set -u
root="$(cd "$(dirname "$0")/.." && pwd -P)"
fail() {
  echo "asan: $*" >&2
  exit 1
}
host=x86_64-unknown-linux-gnu
[ "$(uname -m)" = x86_64 ] && [ "$(uname -s)" = Linux ] || fail "x86-64 Linux only"
[ $# -eq 0 ] || fail "usage: sh scripts/asan.sh"
NIGHTLY=$(sh "$root/scripts/tsan.sh" --nightly) || exit 1
export RUSTUP_AUTO_INSTALL=0
unset RUSTUP_TOOLCHAIN
work="$root/target/asan"
mkdir -p "$work" || fail "no target/asan"
flags="-Zsanitizer=address -Cforce-frame-pointers=yes"
# A test asks for more memory than there is and is held to the refusal
# (`db::blocks`): the allocator answers it as the system's does. What a test
# leaves allocated at its end is not looked for.
export ASAN_OPTIONS="detect_leaks=0:allocator_may_return_null=1"

# show LOG [REPORT]: what a log says of its failure (scripts/said.py), since a
# hosted machine's files go with it.
show() {
  python3 "$root/scripts/said.py" "$@" >&2
}

# 1. The red input.
cat > "$work/red.rs" <<'RED'
fn main() {
    let p = Box::into_raw(Box::new(std::hint::black_box(7u64)));
    drop(unsafe { Box::from_raw(p) });
    println!("{}", unsafe { std::ptr::read_volatile(p) });
}
RED
# shellcheck disable=SC2086
rustc +"$NIGHTLY" $flags --target $host -o "$work/red" "$work/red.rs" ||
  fail "the red input does not build"
if "$work/red" > "$work/red.log" 2>&1; then
  fail "the red input: a read of a freed box ended well"
fi
grep -q "ERROR: AddressSanitizer: heap-use-after-free" "$work/red.log" || {
  show "$work/red.log" "ERROR: AddressSanitizer"
  fail "the red input: a read of a freed box was not reported ($work/red.log)"
}
echo "asan: the red input's read of a freed box is reported"

# 2. The tree: what is left out of it, and the rest built and run.
cd "$root" || exit 1
litmus="it counts how often the processor reorders two threads, which the sanitizer's own work hides"
trim="it waits for a trim of the C library's allocator, and the sanitizer has its own"
cuts="it opens a store at every step of a run, one after another, and does not end in half an hour"
long="it does not end in a quarter hour, and tests/fuzz.rs reads the same forms"
locked="it asks the kernel to lock its pages, and the sanitizer answers that call itself"
full="it uses up the mappings a process may have, and the sanitizer's runtime maps memory of its own as it runs"
heap="it asks which of the C library's heaps a block is of, and the sanitizer has its own allocator"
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
  "resident=it measures what the allocator's trim returns, and the sanitizer has its own allocator" \
  "handle_memos=its bound is on the process's anonymous bytes, which hold the sanitizer's own memory" \
  "trims=$trim" \
  "power=$cuts" "everysync=$cuts" "zpages=$long" \
  "durable::every_honest_power_cut*=$cuts" \
  "durable::damage_to_a_paged_log*=$cuts"
what=$(python3 scripts/sanbins.py --build "$@") || fail "no test binary to build"
# shellcheck disable=SC2086
RUSTFLAGS="$flags" CARGO_TARGET_DIR="$work/target" cargo +"$NIGHTLY" test --target $host \
  --profile checked --features cipher $what --no-run --message-format=json \
  > "$work/build.json" || fail "the build failed"
# What only the fuzz reads: the forms and the options varied.
export ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_ZPAGES=1
python3 scripts/sanbins.py asan "ERROR: AddressSanitizer" "$work/logs" "$@" < "$work/build.json"
