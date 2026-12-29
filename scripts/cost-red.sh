#!/bin/sh
# The red input of scripts/cost.sh: the count is trusted only once it has
# failed where it must, by its exit status, and passed where it must.
#
#   sh scripts/cost-red.sh
#
# Fifteen steps, each a fact about the job and not about the engine:
#   A. the comparator (scripts/cost-diff.py) over made-up counts: a hot
#      function that gains while the total stands still is red; a total that
#      gains in no hot function is green; a side whose toggle collected
#      nothing is red; identical counts are green; and over names as
#      callgrind prints them, a hot function's closure that gains is red, a
#      function that names a hot one only in its generic arguments is not
#      it, and a probe in which no hot line names a function is red; a line
#      ending in `::` takes in its module, and a `!` line takes one back out;
#      an `@` line takes one out with no toggle alone, and out of the total
#      the cipher's build is held by, and one that names its probes in those
#      alone, under a toggle too: the seal's wait in `land` by the tree's list,
#      with what stands beside it held;
#      a line is no prefix of a name, so `read_all` is not `read_all_untimed`.
#      A function moved into a part of `src/db.rs` is the function it was.
#      The slacks: with no toggle, an instruction every sixty-four operations
#      is red and one every two hundred green; under a toggle, a hundred
#      instructions over the run are red and thirty-two green, whatever the
#      operations. Under a toggle every function built from source is hot --
#      the engine's on no line, a library's over the suite's types or its
#      own, one with a bare name -- and so is an unscoped `~` line's; libc's is red at
#      half again its count and ten an operation and green at its measured
#      noise, and a `!` line's is never hot. With no toggle, every function
#      of the engine by name is hot, a new one included, and one with a bare
#      name in a file of the workspace; libc's and a library's are not. A `~`
#      line holds its function to its own bound, red past it, the larger of
#      two lines' where both name it, which two of one path in one probe may
#      not; one with no bound is refused; one that
#      names its probes holds in those alone, a toggled one included; and
#      under a toggle one that names libc's function holds it to the bound
#      in place of the library tests, red past it where the tests read noise
#      and green under it where they read red, while a library function no
#      line names in the probe is held to the tests beside it; and one that
#      names a library function bounds its monomorphs over the engine's
#      types, green under the bound and red past it, and no function of
#      another name, whether it names them by the function's name or as
#      `<path> (over the engine)`, the comparator's key.
#      One function new where one of its type is gone is held to the
#      difference, its closures too, and any other new one to all of its count.
#      A `+` line's gain is allowed once: green up to it, red past it, red
#      where the base's list has the line too, in the probes it names alone;
#      two on one function add up, and one that names no probe or no gain is
#      refused. The tree's own list allows a point read no gain.
#      A listing whose functions do not sum to its program total,
#      or that has none, is red, and a mode the comparator does not know is
#      refused.
#   G. the group: `check.sh cost` exits non-zero where cost-red.sh fails, and
#      stops there, and where cost.sh fails; and cost.sh over a BASE that
#      names no commit exits 2 and names it, before anything is made, as it
#      does where COST_TARGET, COST_HEAD_TARGET or COST_BASE_TARGET is set,
#      a target the build's fixed paths have no room for, and where another
#      count holds the build's lock; and the group's halves, `cost-red` and
#      `cost-count`, exit non-zero where their own script fails, the count's
#      saying where its red input runs.
#   V. the job over a scratch copy whose suite's `supdb_get` reads a value's
#      length and not the value, and over one whose sink is `#[inline(never)]`:
#      exit 2 before anything is built, the suite's per-operation code
#      differing between the two sides.
#   S. the job over a scratch copy of this tree as it stands, against HEAD:
#      exit 0, `cost: green`, the two sides' probe binaries the same bytes,
#      both sides' read probe counted under SUPDB_IDLE_SLEEP=off by the
#      probe's line at its end (`supdb-idle off=1 sleeps=0`, and none run
#      without it), and
#      no hot function of the point read's toggle moved by one
#      instruction -- the two sides are built at one path in one target, so
#      a head whose engine is the base's builds nothing the base did not,
#      and a count that moves is the engine's and not the build's. libc's
#      counts may move: they follow the addresses they are handed, and the
#      point read's memcmp moved by most of an instruction a read between
#      two runs of one build.
#   B. the job over a scratch copy of this tree whose `Reader::read_all`
#      begins with a load of the store's pager and a branch on it -- the
#      shape CLAUDE.md records a plain store once paid -- against HEAD: exit
#      1, `cost: RED`, and the gain reported in a hot function. The edit
#      reaches the head's build only through the sync of the head's tree
#      over the base's build, so B holds that the sync builds what it
#      changes, and U and K hold it for a function out of line.
#   W. the job over a scratch copy whose point read loops sixty-four times
#      first in the build with the cipher alone, against HEAD: exit 1,
#      `cost: RED`, the whole read reported red, and no hot function by
#      the count by function, which reads base against head, both without.
#   U. the job's scan probe over a scratch copy whose
#      `Reader::install_ahead` -- out of line, run once a scan, and on no
#      line of the hot list -- begins with the load and the branch of B,
#      against HEAD: exit 1, `cost: RED`, the gain reported in
#      install_ahead. A toggle's whole engine is hot, not the list's.
#   K. the job's durable ordered load over a scratch copy whose run's
#      append calls a new helper of its own, out of line, at every key, against
#      HEAD: exit 1, `cost: RED`, the gain reported in the helper. A probe
#      with no toggle holds the engine's every function, not the list's.
#   T. the job over a scratch copy whose every commit runs a thousand-step
#      loop first, against HEAD: exit 0, `cost: green` -- the point read's
#      probe commits its load before the toggle starts, so a probe counts
#      its operation and not the setup around it.
#   C. the job over a scratch copy whose probe, and nothing else, reads
#      every key twice, against HEAD: exit 0, `cost: green` -- the probe is
#      the head's on both sides, so a probe that changes is no cost.
#   Q. the job's shared-table probes, the read and the update at the
#      suite's shape, over a scratch copy whose sequence-lock copy
#      (`copy_bytewise`) begins with the load and the branch of B, against
#      HEAD: exit 1, `cost: RED`, the gain reported in the read's function
#      and in the update's, which the copy is inlined into.
#   R. the probes' link: a program built here, padded with thread-local
#      data until lld lays its data segment on the page where its RELRO
#      segment ends, which valgrind reads no symbols of with RELRO and whose
#      toggle collects nothing -- the job's NO SYMBOLS -- and which, linked
#      with the flag scripts/cost.sh links its probes with
#      (`cost.sh --probe-link`), valgrind reads and counts. The same program
#      off that page, with RELRO, is read: the layout is the cause.
#   H. the job's own script with the buffered load's stores at 100,000 keys, past
#      where the segment writer's helper thread starts: exit 2, the thread
#      named, and no count of the head's. And with the thread's name in it
#      another: exit 2 over the durable load, in which it starts.
#   E. the scan's probe run as the count runs it (`cost.sh --counted`), under
#      two environments and from two directories with two TMPDIRs: one listing,
#      to the instruction. So does a copy of it that reads one entry more where
#      the stack begins at an odd multiple of sixteen; and that copy's count
#      moves with sixteen bytes more of the caller's variables where the
#      caller's environment is let in, and with sixteen more of its TMPDIR
#      where that alone is. And the probe over a heap that does not begin each
#      block at a page's start says so and does not run: there libc's compare
#      and its copy count by where a block lies, which follows what the store's
#      own threads allocated, and when.
#   D. the job's merge probe, which opens a store a round, over a scratch copy
#      whose count of a file's cached pages (`vault::File::cached_pages`) maps
#      it to be read, against HEAD: exit 1, `cost: RED`, and the copy an open
#      makes of a file whose pages will not go in the head's listing and not in
#      the base's: in the listing, since three copies are fewer instructions
#      than a gain has to be to be reported. valgrind
#      reads the head of a file mapped so, and the count then finds it held:
#      mapped with no access, the opens counted are the opens a store makes.
# S, B, W, T and C count the point read alone, U the scan, K the ordered load,
# Q the shared table, H a load of either arm, E the scan and D the merge, and
# all eleven build in the count's own target, at its fixed path (scripts/cost.sh), which keeps RocksDB
# built from one run to the next. Everything else is made under COST_RED_DIR (default
# $TMPDIR/supdb-cost-red-PID) and removed at the end, pass or fail.
# COST_RED_STEPS (default every step, in the order of STEPS below) runs the
# steps it names, in the order named, as the machines of
# .github/workflows/cost.yml share them, and each step's checks are the ones
# above whichever runs. The last line is `cost-red: ok` or names the step
# that went wrong; exit 0 or 1.
#
# COST_RED_ANCHORS=1 makes every step's edit of the tree as it stands and
# builds nothing: each edit's text found once, the job not run, in the time
# a copy of the tree takes. The `lint` group runs it, since the whole job
# runs only where CI runs it, after a merge: two edits of db.rs named text a
# change and a merge had replaced, and the group read red two days after the
# first of them, where the gate had passed every day.
set -eu
ROOT=$(git rev-parse --show-toplevel)
R=${COST_RED_DIR:-${TMPDIR:-/tmp}/supdb-cost-red-$$}
rm -rf "$R"
mkdir -p "$R/fx"
trap 'rm -rf "$R"' EXIT
fail() {
    echo "cost-red: $1"
    exit 1
}

step_A() {
# A. The comparator, over a hundred thousand made-up operations.
hot="$R/fx/hot.txt"
was="$R/fx/was.txt" # the list as the base has it
: >"$was"
printf '%s\n' '# a comment' 'supdb::db::Reader::read_all' >"$hot"
LIBC=./string/../sysdeps/x86_64/multiarch/memmove-vec-unaligned-erms.S
STD=/rustc/0000/library/alloc/src/raw_vec/mod.rs
row() { # instructions function [file: the workspace's by default]
    printf ' %s ( 1.00%%)  %s:%s [/bin/x]\n' "$1" "${3:-src/db.rs}" "$2"
}
# A listing ends in its program total, as callgrind_annotate's does: the
# sum of its rows where a fixture has written none.
totalled() { # fixture -> the fixture with its total
    if grep -q 'PROGRAM TOTALS' "$1"; then
        cat "$1"
    else
        cat "$1"
        awk '{ gsub(",", "", $1); s += $1 } END { printf " %d (100.0%%)  PROGRAM TOTALS\n", s }' "$1"
    fi
}
LIST='nothing::'
OWN='supdb::,supdb_bench::,read_only::'
diffs() { # head-fixture mode own -> the comparator's exit status
    totalled "$R/fx/base" >"$R/fx/base.t"
    totalled "$R/fx/$1" >"$R/fx/$1.t"
    st=0
    python3 "$ROOT/scripts/cost-diff.py" "$R/fx/base.t" "$R/fx/$1.t" 100000 "$hot" "$was" "$1" "$2" "$3" >"$R/fx/$1.out" || st=$?
    echo "$st"
}
# The list alone (a probe with no toggle, whose own names are none here).
{ row 4,000,000 'supdb::db::Reader::read_all'; row 2,000,000 'supdb::db::Other::f'; } >"$R/fx/base"
{ row 4,800,000 'supdb::db::Reader::read_all'; row 1,200,000 'supdb::db::Other::f'; } >"$R/fx/a1"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 3,000,000 'supdb::db::Other::f'; } >"$R/fx/a2"
: >"$R/fx/a3"
cp "$R/fx/base" "$R/fx/a4"
[ "$(diffs a1 whole "$LIST")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Reader::read_all' "$R/fx/a1.out" ||
    fail "A: a hot function's gain under a level total was not red"
[ "$(diffs a2 whole "$LIST")" = 0 ] || fail "A: a total's gain in no hot function was not green"
[ "$(diffs a3 whole "$LIST")" = 1 ] && grep -q 'EMPTY: the head side' "$R/fx/a3.out" ||
    fail "A: a side that collected nothing was not red"
[ "$(diffs a4 whole "$LIST")" = 0 ] || fail "A: identical counts were not green"
# Names as callgrind prints them: a method as `<T>::f`, a monomorph with its
# arguments. A closure of a hot function that gains is red; a function that
# only names a hot function in its generic arguments is not that function;
# a probe in which no hot line names a function is red.
printf '%s\n' 'supdb::db::Reader::read_all_in' 'supdb_bench::engines::supdb_range' >"$hot"
g='<supdb::db::Reader>::read_all_in::<supdb_bench::engines::supdb_get::{closure#0}>::{closure#5}'
o='<supdb::blob::Blob<supdb::bytes::MmapBytes>>::read_exts_inline::<supdb_bench::engines::supdb_range::{closure#0}>'
{ row 4,000,000 "$g"; row 2,000,000 "$o"; } >"$R/fx/base"
{ row 4,800,000 "$g"; row 1,200,000 "$o"; } >"$R/fx/a5"
{ row 4,000,000 "$g"; row 3,000,000 "$o"; } >"$R/fx/a6"
{ row 4,000,000 'supdb::db::Other::f'; } >"$R/fx/a7"
[ "$(diffs a5 whole "$LIST")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Reader::read_all_in::{closure#5}' "$R/fx/a5.out" ||
    fail "A: a hot function's closure, named as callgrind names it, was not red"
[ "$(diffs a6 whole "$LIST")" = 0 ] || fail "A: a function named in another's generic arguments was taken for it"
cp "$R/fx/a7" "$R/fx/base"
[ "$(diffs a7 whole "$LIST")" = 1 ] && grep -q 'NO HOT' "$R/fx/a7.out" ||
    fail "A: a probe in which no hot line names a function was not red"
# A function moved into a part of `src/db.rs` is the function it was: the same
# count is green, a gain is red under its old name, and a module of the
# engine that is no part keeps its own.
printf '%s\n' 'supdb::db::Reader::read_all' 'supdb::db::copy_out' >"$hot"
{ row 4,000,000 '<supdb::db::Reader>::read_all'; row 1,000,000 'supdb::db::copy_out'; } >"$R/fx/base"
{ row 4,000,000 '<supdb::db::handle::Reader>::read_all' src/db/reader_get.rs
  row 1,000,000 'supdb::db::memtable::copy_out' src/db/memtable.rs; } >"$R/fx/a37"
{ row 4,800,000 '<supdb::db::handle::Reader>::read_all' src/db/reader_get.rs
  row 1,000,000 'supdb::db::memtable::copy_out' src/db/memtable.rs; } >"$R/fx/a38"
{ row 4,000,000 '<supdb::db::handle::Reader>::read_all' src/db/reader_get.rs
  row 1,000,000 'supdb::db::zfile::copy_out' src/db/zfile.rs; } >"$R/fx/a39"
[ "$(diffs a37 toggle "$OWN")" = 0 ] ||
    fail "A: a function moved into a part of the engine was not the function it was: $(cat "$R/fx/a37.out")"
[ "$(diffs a38 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Reader::read_all' "$R/fx/a38.out" ||
    fail "A: a gain in a function moved into a part of the engine was not red"
[ "$(diffs a39 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::zfile::copy_out' "$R/fx/a39.out" ||
    fail "A: a function of a module that is no part was read as the engine's own"
# A part is one whatever visibility `src/db.rs` takes it in at: the crate's
# (`segment`) and its own (`wal`) as the public one above.
for t in 'pub(crate) use segment::*;' 'use wal::*;'; do
    grep -qxF "$t" "$ROOT/src/db.rs" || fail "A: src/db.rs has no line \`$t\` for this step to read"
done
printf '%s\n' 'supdb::db::Reader::read_all' >"$hot"
{ row 4,000,000 '<supdb::db::Reader>::read_all'; row 3,800,000 '<supdb::db::Seg>::word'
  row 700,000 '<supdb::db::Wal>::put_out'; } >"$R/fx/base"
{ row 4,000,000 '<supdb::db::handle::Reader>::read_all' src/db/reader_get.rs
  row 3,800,000 '<supdb::db::segment::Seg>::word' src/db/segment.rs
  row 700,000 '<supdb::db::wal::Wal>::put_out' src/db/wal.rs; } >"$R/fx/a40"
[ "$(diffs a40 toggle "$OWN")" = 0 ] && grep -q '^  0 functions moved' "$R/fx/a40.out" ||
    fail "A: a function moved into a part src/db.rs takes in privately was not the function it was: $(cat "$R/fx/a40.out")"
# A line ending in `::` takes in its module, and a `!` line takes a
# function back out of it.
printf '%s\n' 'supdb::db::zfile::' '!supdb::db::zfile::read_budget' >"$hot"
{ row 1,000,000 'supdb::db::zfile::read_budget'; row 1,000,000 '<supdb::db::zfile::ZCursor>::open_at'; } >"$R/fx/base"
{ row 1,900,000 'supdb::db::zfile::read_budget'; row 1,000,000 '<supdb::db::zfile::ZCursor>::open_at'; } >"$R/fx/a8"
{ row 1,000,000 'supdb::db::zfile::read_budget'; row 1,900,000 '<supdb::db::zfile::ZCursor>::open_at'; } >"$R/fx/a9"
[ "$(diffs a8 whole "$LIST")" = 0 ] || fail "A: a function a ! line takes out was counted"
[ "$(diffs a8 toggle "$OWN")" = 0 ] || fail "A: a function a ! line takes out was counted under a toggle"
[ "$(diffs a9 whole "$LIST")" = 1 ] && grep -q 'HOT GAINED: supdb::db::zfile::ZCursor::open_at' "$R/fx/a9.out" ||
    fail "A: a function of a hot module was not red"
# An `@` line takes its function out with no toggle and not under one, and
# out of what the cipher's build is held by, which leaves the rest whole.
printf '%s\n' 'supdb::db::zfile::' '@supdb::db::zfile::read_budget' >"$hot"
[ "$(diffs a8 whole "$LIST")" = 0 ] || fail "A: with no toggle, a function an @ line names was held"
[ "$(diffs a8 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::zfile::read_budget' "$R/fx/a8.out" ||
    fail "A: under a toggle, a function an @ line names was not held"
[ "$(diffs a9 whole "$LIST")" = 1 ] || fail "A: beside an @ line, the rest of its module was not held"
# One that names its probes takes it out there, under a toggle too, and in no
# other; what is beside it is held. The tree's own, in `land`: the probe's wait
# gains and is green, and what lands after it gains and is red.
for m in toggle whole; do
    printf '%s\n' 'supdb::db::zfile::' '@a8,a9: supdb::db::zfile::read_budget' >"$hot"
    [ "$(diffs a8 $m "$OWN")" = 0 ] || fail "A: $m: a function an @ line takes out of its probe was held"
    [ "$(diffs a9 $m "$OWN")" = 1 ] || fail "A: $m: beside an @ line of its probe, the rest was not held"
    printf '%s\n' 'supdb::db::zfile::' '@a9: supdb::db::zfile::read_budget' >"$hot"
    [ "$(diffs a8 $m "$OWN")" = 1 ] || fail "A: $m: an @ line of another probe took its function out"
done
printf '%s\n' 'supdb::db::zfile::' '@a8 supdb::db::zfile::read_budget' >"$hot"
[ "$(diffs a8 toggle "$OWN")" = 2 ] || fail "A: an @ line of no shape was not refused"
lands() { # wait-count caller-count -> a listing of land
    row 60,000,000 'supdb::db::Reader::read_all'
    row "$1" 'land_probe::alone' bench/examples/land_probe.rs
    row "$2" '<supdb::db::Maint>::land_sealed'
}
cp "$R/fx/base" "$R/fx/base.kept"
hot=$ROOT/scripts/cost-hot.txt
lands 100,000 100,000 >"$R/fx/base"
lands 900,000 100,000 >"$R/fx/land"
[ "$(diffs land toggle "$OWN")" = 0 ] || fail "A: a longer wait of the probe's in land was red: $(cat "$R/fx/land.out")"
lands 100,000 100,100 >"$R/fx/land"
[ "$(diffs land toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Maint::land_sealed ' "$R/fx/land.out" ||
    fail "A: a gain beside the probe's wait in land was not red"
hot="$R/fx/hot.txt"
mv "$R/fx/base.kept" "$R/fx/base"
printf '%s\n' 'supdb::db::zfile::' '@supdb::db::zfile::read_budget' >"$hot"
[ "$(diffs a8 whole "$LIST")" = 0 ] && [ "$(diffs a9 whole "$LIST")" = 1 ] || fail "A: the @ line's fixtures did not stand"
held() { python3 "$ROOT/scripts/cost-diff.py" held "$R/fx/$1.t" "$hot" held; }
[ "$(held a8)" = 1000000 ] && [ "$(held a9)" = 1900000 ] ||
    fail "A: what an @ line leaves of a total is $(held a8) and $(held a9), not 1000000 and 1900000"
if python3 "$ROOT/scripts/cost-diff.py" held "$R/fx/a8" "$hot" held >/dev/null; then
    fail "A: a listing with no program total was held by one"
fi
# A line names a function and what is below it, never a function whose
# name only begins with it.
printf '%s\n' 'supdb::db::Reader::read_all' >"$hot"
{ row 1,000,000 '<supdb::db::Reader>::read_all::<G>'; row 1,000,000 '<supdb::db::Reader>::read_all_untimed'; } >"$R/fx/base"
{ row 1,000,000 '<supdb::db::Reader>::read_all::<G>'; row 1,900,000 '<supdb::db::Reader>::read_all_untimed'; } >"$R/fx/a10"
[ "$(diffs a10 whole "$LIST")" = 0 ] || fail "A: a function whose name begins with a hot line's was taken for it"
# The slacks. With no toggle, a hundredth of an instruction an operation:
# one instruction a block of sixty-four keys is red, a two-hundredth green.
{ row 4,000,000 'supdb::db::Reader::read_all'; } >"$R/fx/base"
{ row 4,001,563 'supdb::db::Reader::read_all'; } >"$R/fx/a11"
{ row 4,000,500 'supdb::db::Reader::read_all'; } >"$R/fx/a12"
[ "$(diffs a11 whole "$LIST")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Reader::read_all ' "$R/fx/a11.out" ||
    fail "A: an instruction every sixty-four operations was not red without a toggle"
[ "$(diffs a12 whole "$LIST")" = 0 ] || fail "A: a two-hundredth of an instruction an operation was red without a toggle"
# Under a toggle, a few instructions over the run, whatever the operations:
# the same sixty-fourth an operation is red, and so is a hundred over the
# run; thirty-two over the run is green.
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,000,000 '<supdb::db::Reader>::install_ahead'; } >"$R/fx/base"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,001,563 '<supdb::db::Reader>::install_ahead'; } >"$R/fx/a19"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,000,100 '<supdb::db::Reader>::install_ahead'; } >"$R/fx/a20"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,000,032 '<supdb::db::Reader>::install_ahead'; } >"$R/fx/a12t"
[ "$(diffs a19 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Reader::install_ahead ' "$R/fx/a19.out" ||
    fail "A: under a toggle, an instruction every sixty-four operations was not red"
[ "$(diffs a20 toggle "$OWN")" = 1 ] || fail "A: under a toggle, a hundred instructions over the run were not red"
[ "$(diffs a12t toggle "$OWN")" = 0 ] || fail "A: under a toggle, thirty-two instructions over the run were red"
# What a toggle holds: every function built from source, the engine's on
# no line, a library's instantiated over the suite's and a library's own;
# libc's only past its own noise; a `!` line's never.
w='<std::thread::local::LocalKey<core::cell::RefCell<alloc::vec::Vec<u8>>>>::with::<supdb_bench::engines::consume::{closure#0}, ()>'
lib='<alloc::raw_vec::RawVec<u8>>::grow_one'
printf '%s\n' 'supdb::db::Reader::read_all' '!supdb::db::zfile::read_budget' '~supdb::db::Reader::sweep_retired_states 5' >"$hot"
base_rows() { # memcpy memcmp malloc install_ahead with grow_one read_budget sweep helper
    row 4,000,000 'supdb::db::Reader::read_all'
    row "$1" '__memcpy_avx_unaligned_erms' "$LIBC"
    row "$2" '__memcmp_avx2_movbe' ./string/../sysdeps/x86_64/multiarch/memcmp-avx2-movbe.S
    row "$3" '_int_malloc' ./malloc/./malloc/malloc.c
    row "$4" '<supdb::db::Reader>::install_ahead'
    row "$5" "$w" "$STD"
    row "$6" "$lib" "$STD"
    row "$7" 'supdb::db::zfile::read_budget'
    row "$8" '<supdb::db::Reader>::sweep_retired_states'
    [ "$9" = 0 ] || row "$9" 'cost_mutant_helper' src/bytes.rs
}
base_rows 2,000,000 2,000,000 48,000,000 1,000,000 1,000,000 1,000,000 1,000,000 1,000,000 0 >"$R/fx/base"
base_rows 2,000,000 2,000,000 48,000,000 1,300,000 1,000,000 1,000,000 1,000,000 1,000,000 0 >"$R/fx/a13"
base_rows 2,000,000 2,083,000 48,240,000 1,000,000 1,000,000 1,000,000 1,900,000 1,000,000 0 >"$R/fx/a14"
base_rows 2,000,000 2,000,000 48,000,000 1,000,000 1,300,000 1,000,000 1,000,000 1,000,000 0 >"$R/fx/a16"
base_rows 3,000,000 2,000,000 48,000,000 1,000,000 1,000,000 1,000,000 1,000,000 1,000,000 0 >"$R/fx/a21"
base_rows 2,000,000 2,000,000 48,000,000 1,000,000 1,000,000 1,900,000 1,000,000 1,000,000 0 >"$R/fx/a22"
base_rows 2,000,000 2,000,000 48,000,000 1,000,000 1,000,000 1,000,000 1,000,000 1,400,000 0 >"$R/fx/a25"
base_rows 2,000,000 2,000,000 48,000,000 1,000,000 1,000,000 1,000,000 1,000,000 1,000,000 300,000 >"$R/fx/a26"
base_rows 2,000,000 2,000,000 48,000,000 1,000,000 1,000,000 1,000,000 1,000,000 1,000,000 2,000 >"$R/fx/a24"
[ "$(diffs a13 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Reader::install_ahead ' "$R/fx/a13.out" ||
    fail "A: under a toggle, a function of the engine on no line gained and was not red"
[ "$(diffs a14 toggle "$OWN")" = 0 ] ||
    fail "A: under a toggle, libc's noise (memcmp four percent, the allocator half a percent) or a ! line's function was red"
[ "$(diffs a16 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: std::thread::local::LocalKey::with (over the engine) ' "$R/fx/a16.out" ||
    fail "A: under a toggle, a library function instantiated over the suite's gained and was not red"
[ "$(diffs a21 toggle "$OWN")" = 1 ] && grep -q 'LIBRARY GAINED: __memcpy_avx_unaligned_erms ' "$R/fx/a21.out" ||
    fail "A: under a toggle, libc's copy at half again its count, ten an operation, was not red"
[ "$(diffs a22 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: alloc::raw_vec::RawVec::grow_one ' "$R/fx/a22.out" ||
    fail "A: under a toggle, a library function built from source gained and was not red"
[ "$(diffs a25 toggle "$OWN")" = 1 ] || fail "A: under a toggle, a ~ line's function gained and was not red"
[ "$(diffs a26 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: cost_mutant_helper ' "$R/fx/a26.out" ||
    fail "A: under a toggle, a new function with a bare name was not red"
# What a probe with no toggle holds: the engine's every function by name,
# a new one included, and one with a bare name in a file of the workspace;
# not libc's, not a library's; and a `~` line's to its own bound.
[ "$(diffs a13 whole "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Reader::install_ahead ' "$R/fx/a13.out" ||
    fail "A: without a toggle, a function of the engine on no line gained and was not red"
[ "$(diffs a24 whole "$OWN")" = 1 ] && grep -q 'HOT GAINED: cost_mutant_helper ' "$R/fx/a24.out" ||
    fail "A: without a toggle, a new function in a file of the workspace was not red"
[ "$(diffs a26 whole "$OWN")" = 1 ] || fail "A: without a toggle, a bare-named function of the workspace was not red"
for f in a14 a16 a21 a22 a25; do
    [ "$(diffs $f whole "$OWN")" = 0 ] || fail "A: without a toggle, $f (libc, a library or a ~ line under its bound) was red"
done
# A `~` line's bound is a bound: four an operation past a bound of three is
# red, and named with its bound.
printf '%s\n' 'supdb::db::Reader::read_all' '!supdb::db::zfile::read_budget' '~supdb::db::Reader::sweep_retired_states 3' >"$hot"
[ "$(diffs a25 whole "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Reader::sweep_retired_states .*its bound 3.000' "$R/fx/a25.out" ||
    fail "A: without a toggle, a ~ line's function past its bound was not red"
# Of two lines that name one function, the larger bound holds.
printf '%s\n' 'supdb::db::Reader::read_all' '~supdb::db::Reader::sweep_retired_states 3' '~supdb::db::Reader:: 5' >"$hot"
[ "$(diffs a25 whole "$OWN")" = 0 ] || fail "A: of two ~ lines naming one function, the smaller bound held"
# Two of one path in one probe are refused, whatever their other probes.
for l in 'a25: supdb::db::Reader::sweep_retired_states 3' 'a28,a25: supdb::db::Reader::sweep_retired_states 5'; do
    printf '%s\n' 'supdb::db::Reader::read_all' '~a25,a26: supdb::db::Reader::sweep_retired_states 5' "~$l" >"$hot"
    [ "$(diffs a25 whole "$OWN")" = 2 ] && grep -q 'a line above does' "$R/fx/a25.out" ||
        fail "A: a second ~ line of one function in one probe was not refused"
done
printf '%s\n' 'supdb::db::Reader::read_all' '~a28: supdb::db::Reader::sweep_retired_states 1' '~a25: supdb::db::Reader::sweep_retired_states 5' >"$hot"
[ "$(diffs a25 whole "$OWN")" = 0 ] || fail "A: two probes' ~ lines of one function were taken for one"
# A `~` line with no bound is refused.
printf '%s\n' 'supdb::db::Reader::read_all' '~supdb::db::Reader::sweep_retired_states' >"$hot"
[ "$(diffs a25 whole "$OWN")" = 2 ] && grep -q 'names no bound' "$R/fx/a25.out" ||
    fail "A: a ~ line with no bound was not refused"
# A `~` line that names its probes holds in those alone, and in a probe with
# a toggle too.
printf '%s\n' 'supdb::db::Reader::read_all' '~a28: supdb::db::Reader::sweep_retired_states 5' >"$hot"
cp "$R/fx/a25" "$R/fx/a28"
[ "$(diffs a28 whole "$OWN")" = 0 ] || fail "A: a ~ line naming its probe did not bound its function there"
[ "$(diffs a28 toggle "$OWN")" = 0 ] || fail "A: a ~ line naming a probe with a toggle did not bound its function there"
[ "$(diffs a25 whole "$OWN")" = 1 ] || fail "A: a ~ line naming another probe bounded its function in this one"
# A `~` line that names a library function holds it, under a toggle, to its
# bound in place of the library tests, both ways: libc's compare at 0.83 an
# operation, which those tests call noise, is red past a bound of 0.5, and
# its copy at ten an operation and half again its count, which they call
# red, is green under a bound of 15. A library function no line names in
# the probe is held to the tests still, beside one a line names, and in the
# probe a line does not name.
printf '%s\n' 'supdb::db::Reader::read_all' '~a29: __memcmp_avx2_movbe 0.5' \
    '~a30,a31: __memcpy_avx_unaligned_erms 15' >"$hot"
base_rows 2,000,000 2,083,000 48,000,000 1,000,000 1,000,000 1,000,000 1,000,000 1,000,000 0 >"$R/fx/a29"
cp "$R/fx/a21" "$R/fx/a30"
base_rows 3,000,000 2,500,000 48,000,000 1,000,000 1,000,000 1,000,000 1,000,000 1,000,000 0 >"$R/fx/a31"
[ "$(diffs a29 toggle "$OWN")" = 1 ] &&
    grep -q 'LIBRARY GAINED: __memcmp_avx2_movbe .*its bound 0.500' "$R/fx/a29.out" ||
    fail "A: under a toggle, a library function past its ~ line's bound and under the library tests was not red"
[ "$(diffs a30 toggle "$OWN")" = 0 ] ||
    fail "A: under a toggle, a library function under its ~ line's bound and past the library tests was red"
[ "$(diffs a31 toggle "$OWN")" = 1 ] && grep -q 'LIBRARY GAINED: __memcmp_avx2_movbe ' "$R/fx/a31.out" &&
    ! grep -q 'LIBRARY GAINED: __memcpy' "$R/fx/a31.out" ||
    fail "A: under a toggle, beside a ~ line's library function, one no line names was not held to the library tests"
[ "$(diffs a21 toggle "$OWN")" = 1 ] && grep -q 'LIBRARY GAINED: __memcpy_avx_unaligned_erms ' "$R/fx/a21.out" ||
    fail "A: under a toggle, a library function in a probe its ~ line does not name was not held to the library tests"
# A `~` line names a library function's monomorphs over the engine's types
# by the function's name, the key's "(over the engine)" being no part of a
# line: the suite's use of the thread-local's `with` at three an operation
# is green under a bound of five and red past one of two, and the line
# bounds no function of another name, a library's own beside it red as it
# was.
printf '%s\n' 'supdb::db::Reader::read_all' '~a32,a34: std::thread::local::LocalKey::with 5' \
    '~a33: std::thread::local::LocalKey::with 2' >"$hot"
cp "$R/fx/a16" "$R/fx/a32"
cp "$R/fx/a16" "$R/fx/a33"
cp "$R/fx/a22" "$R/fx/a34"
[ "$(diffs a32 toggle "$OWN")" = 0 ] ||
    fail "A: under a toggle, a library function over the engine under its ~ line's bound was red"
[ "$(diffs a33 toggle "$OWN")" = 1 ] &&
    grep -q 'HOT GAINED: std::thread::local::LocalKey::with (over the engine) .*its bound 2.000' "$R/fx/a33.out" ||
    fail "A: under a toggle, a library function over the engine past its ~ line's bound was not red"
[ "$(diffs a34 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: alloc::raw_vec::RawVec::grow_one ' "$R/fx/a34.out" ||
    fail "A: a ~ line naming a function over the engine bounded a function of another name"
# A `~` line may name a library function's monomorphs over the engine's
# types as the comparator keys them, `<path> (over the engine)`: it holds
# them to its bound, red past it and green under it, and is no line the
# comparator refuses.
printf '%s\n' 'supdb::db::Reader::read_all' \
    '~a35,a36: alloc::raw_vec::RawVec::grow_one (over the engine) 3' >"$hot"
m='<alloc::raw_vec::RawVec<supdb::db::Seg>>::grow_one'
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,000,000 "$m" "$STD"; } >"$R/fx/base"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,250,000 "$m" "$STD"; } >"$R/fx/a35"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,400,000 "$m" "$STD"; } >"$R/fx/a36"
[ "$(diffs a35 toggle "$OWN")" = 0 ] ||
    fail "A: under a toggle, a library monomorph over the engine under its ~ line's bound was not green: $(cat "$R/fx/a35.out")"
[ "$(diffs a36 toggle "$OWN")" = 1 ] && grep -q 'grow_one (over the engine)' "$R/fx/a36.out" ||
    fail "A: under a toggle, a library monomorph over the engine past its ~ line's bound was not red: $(cat "$R/fx/a36.out")"
# A closure called through its trait has spaces in its name. A `+` line that
# names one allows it its gain and no more, and no other closure any.
c='<<supdb::db::RetireList>::new::{closure#1} as core::ops::function::FnOnce<(u64,)>>::call_once'
printf '%s\n' 'supdb::db::Reader::read_all' \
    '+a50,a51,a52: <<supdb::db::RetireList>::new::{closure#1} as core::ops::function::FnOnce>::call_once (over the engine) 2' >"$hot"
row 4,000,000 'supdb::db::Reader::read_all' >"$R/fx/base"
{ cat "$R/fx/base"; row 200,000 "$c" "$STD"; } >"$R/fx/a50"
{ cat "$R/fx/base"; row 300,000 "$c" "$STD"; } >"$R/fx/a51"
{ cat "$R/fx/base"; row 200,000 "$(echo "$c" | sed 's/closure#1/closure#2/')" "$STD"; } >"$R/fx/a52"
[ "$(diffs a50 toggle "$OWN")" = 0 ] ||
    fail "A: a closure called through its trait was not allowed the gain its + line declares: $(cat "$R/fx/a50.out")"
[ "$(diffs a51 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: .*closure#1.*call_once' "$R/fx/a51.out" ||
    fail "A: a closure called through its trait past its + line's gain was not red"
[ "$(diffs a52 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: .*closure#2.*call_once' "$R/fx/a52.out" ||
    fail "A: a + line naming one closure allowed another its gain"
# So has a method of a slice of tuples.
c='<[(u32, u32, u32)]>::partition_point::<<supdb::db::Reader>::rebase_tables::{closure#0}>'
printf '%s\n' 'supdb::db::Reader::read_all' \
    '+a53,a54: <[(u32, u32, u32)]>::partition_point (over the engine) 2' >"$hot"
{ cat "$R/fx/base"; row 200,000 "$c" "$STD"; } >"$R/fx/a53"
{ cat "$R/fx/base"; row 300,000 "$c" "$STD"; } >"$R/fx/a54"
[ "$(diffs a53 toggle "$OWN")" = 0 ] ||
    fail "A: a slice's method was not allowed the gain its + line declares: $(cat "$R/fx/a53.out")"
[ "$(diffs a54 toggle "$OWN")" = 1 ] && grep -q 'HOT GAINED: .*partition_point' "$R/fx/a54.out" ||
    fail "A: a slice's method past its + line's gain was not red"
# A `+` line: a gain of five an operation, in the probe that names it.
of='supdb::db::KeyWord::of'
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,000,000 "$of"; row 2,000,000 '__memcmp_avx2_movbe' "$LIBC"; } >"$R/fx/base"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,500,000 "$of"; row 2,000,000 '__memcmp_avx2_movbe' "$LIBC"; } >"$R/fx/a50"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,500,100 "$of"; row 2,000,000 '__memcmp_avx2_movbe' "$LIBC"; } >"$R/fx/a51"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,000,000 "$of"; row 2,500,000 '__memcmp_avx2_movbe' "$LIBC"; } >"$R/fx/a52"
for m in toggle whole; do
    printf '%s\n' 'supdb::db::Reader::read_all' >"$hot"
    [ "$(diffs a50 $m "$OWN")" = 1 ] || fail "A: $m: five an operation more, declared nowhere, was not red"
    printf '%s\n' 'supdb::db::Reader::read_all' "+a50,a51: $of 5" >"$hot"
    [ "$(diffs a50 $m "$OWN")" = 0 ] || fail "A: $m: a declared gain was red: $(cat "$R/fx/a50.out")"
    grep '^+' "$hot" >"$was"
    [ "$(diffs a50 $m "$OWN")" = 1 ] && grep -q "HOT GAINED: $of " "$R/fx/a50.out" &&
        grep -q 'declared gain spent' "$R/fx/a50.out" ||
        fail "A: $m: a gain the base's list declares already was allowed again"
    # Twice in the head's list and once in the base's: one is fresh.
    printf '%s\n' 'supdb::db::Reader::read_all' "+a50,a51: $of 5" "+a50,a51: $of 5 adds" >"$hot"
    [ "$(diffs a50 $m "$OWN")" = 0 ] || fail "A: $m: a line written a second time was spent by the first"
    : >"$was"
    printf '%s\n' 'supdb::db::Reader::read_all' "+a51: $of 5" >"$hot"
    [ "$(diffs a50 $m "$OWN")" = 1 ] || fail "A: $m: a gain declared in another probe was allowed"
    # Two raises of one function add up.
    printf '%s\n' 'supdb::db::Reader::read_all' "+a50: $of 3" "+a50,a51: $of 2 adds" >"$hot"
    [ "$(diffs a50 $m "$OWN")" = 0 ] || fail "A: $m: two declared gains of one function did not add up"
done
# A second line over a function of one probe says that it adds: one step
# declared twice would be let through twice. A line for a function covers what
# stands under it.
for l in "$of 2" "$of::{closure#0} 2" 'supdb::db::KeyWord:: 2'; do
    printf '%s\n' 'supdb::db::Reader::read_all' "+a50: $of 5" "+a50,a51: $l" >"$hot"
    [ "$(diffs a50 toggle "$OWN")" = 2 ] && grep -q 'covers what `+a50: .* 5` does' "$R/fx/a50.out" ||
        fail "A: a second line over one function, \`$l\`, was not refused: $(cat "$R/fx/a50.out")"
done
printf '%s\n' 'supdb::db::Reader::read_all' "+a50: $of 5" "+a51: $of 2" "+a50: ${of}f 2" >"$hot"
[ "$(diffs a50 toggle "$OWN")" = 0 ] || fail "A: a line of another probe or function was taken for a second one"
# The heap a landing probe brings is held as a library is, and another
# function of the probe's as the engine is.
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,000,000 land_probe::heap::free bench/examples/probe_heap/mod.rs; row 1,000,000 land_probe::rounds bench/examples/land_probe.rs; } >"$R/fx/base"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,040,000 land_probe::heap::free bench/examples/probe_heap/mod.rs; row 1,040,000 land_probe::rounds bench/examples/land_probe.rs; } >"$R/fx/a53"
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,300,000 land_probe::heap::free bench/examples/probe_heap/mod.rs; row 1,000,000 land_probe::rounds bench/examples/land_probe.rs; } >"$R/fx/a54"
printf '%s\n' 'supdb::db::Reader::read_all' >"$hot"
[ "$(diffs a53 toggle "$OWN")" = 1 ] && [ "$(grep 'GAINED: ' "$R/fx/a53.out" | cut -d' ' -f3-5)" = 'HOT GAINED: land_probe::rounds' ] ||
    fail "A: the probe's heap was not held as a library: $(cat "$R/fx/a53.out")"
[ "$(diffs a54 toggle "$OWN")" = 1 ] && grep -q 'LIBRARY GAINED: land_probe::heap::free ' "$R/fx/a54.out" ||
    fail "A: the probe's heap was held to nothing: $(cat "$R/fx/a54.out")"
# A `~` or `@` line whose function the binaries it is of do not have is told.
gone() { # line -> the check's exit status, over a probe with a toggle and two without
    printf '%s\n' 'supdb::db::Reader::read_all' "$1" >"$hot"
    st=0
    python3 "$ROOT/scripts/cost-diff.py" gone "$hot" one=toggle="$R/fx/one" two=whole="$R/fx/two" three=whole="$R/fx/three" >"$R/fx/gone.out" || st=$?
    echo "$st"
}
echo '00000000000801c0 t <supdb::db::Maint>::land_front' >"$R/fx/one"
echo '00000000000801c0 t <supdb::db::Maint>::z_tick::{closure#0}' >"$R/fx/two"
echo '00000000000801c0 t <supdb::db::Maint>::other' >"$R/fx/three"
for l in '~one: supdb::db::Maint::land_front 1' '@one: supdb::db::Maint::land_front' '@supdb::db::Maint::z_tick' \
    '~four: supdb::db::Maint::none 1' '~one: memcpy 1' '+one: supdb::db::Maint::none 1'; do
    [ "$(gone "$l")" = 0 ] || fail "A: the line \`$l\` was said to name nothing: $(cat "$R/fx/gone.out")"
done
for l in '~one: supdb::db::Maint::land 1' '@one,two: supdb::db::Maint::land_front' '@supdb::db::Maint::land_front' '~supdb::db::Maint::none 1'; do
    [ "$(gone "$l")" = 1 ] && grep -qF "the line \`$l\` names no function of " "$R/fx/gone.out" ||
        fail "A: the line \`$l\`, whose function is in no binary of its probes', was not told"
done
{ row 4,000,000 'supdb::db::Reader::read_all'; row 1,000,000 "$of"; row 2,000,000 '__memcmp_avx2_movbe' "$LIBC"; } >"$R/fx/base"
printf '%s\n' 'supdb::db::Reader::read_all' "+a50,a51: $of 5" >"$hot"
[ "$(diffs a51 toggle "$OWN")" = 1 ] && grep -q "HOT GAINED: $of .*declared 5 an op" "$R/fx/a51.out" ||
    fail "A: a hundred instructions past a declared gain were not red"
printf '%s\n' 'supdb::db::Reader::read_all' '+a52: __memcmp_avx2_movbe 4' >"$hot"
[ "$(diffs a52 toggle "$OWN")" = 0 ] || fail "A: a library function's declared gain was red"
printf '%s\n' 'supdb::db::Reader::read_all' '+a52: __memcmp_avx2_movbe 2' >"$hot"
[ "$(diffs a52 toggle "$OWN")" = 1 ] || fail "A: a library function past its declared gain was not red"
for l in "+$of 5" "+a50: $of"; do
    printf '%s\n' 'supdb::db::Reader::read_all' "$l" >"$hot"
    [ "$(diffs a50 toggle "$OWN")" = 2 ] || fail "A: the line \`$l\` was not refused"
done
# The tree's own list, itself the base's: no function of the point read's is
# let gain.
{ row 60,000,000 'supdb::db::Reader::read_all'; row 2,400,000 "$of"; row 1,900,000 'supdb::db::Seg::word'; } >"$R/fx/base"
{ row 60,000,000 'supdb::db::Reader::read_all'; row 4,799,500 "$of"; row 3,799,500 'supdb::db::Seg::word'; } >"$R/fx/read"
hot=$ROOT/scripts/cost-hot.txt
was=$hot
[ "$(diffs read toggle "$OWN")" = 1 ] && [ "$(grep -c 'HOT GAINED: ' "$R/fx/read.out")" = 2 ] ||
    fail "A: the tree's list let a point read's functions gain: $(cat "$R/fx/read.out")"
hot="$R/fx/hot.txt"
was="$R/fx/was.txt"
printf '%s\n' 'supdb::db::Reader::read_all' >"$hot"
# One function of a type gone and one new: held to the difference of their
# counts. A gain past the slack is red still, and so is a new one where two
# went, where two came, where none went, and where the one that went is another
# type's.
printf '%s\n' 'supdb::db::Reader::read_all' >"$hot"
all() { row 4,000,000 'supdb::db::Reader::read_all'; }
fell='<supdb::bytes::MmapBytes>::open'
{ all; row 395,200 "$fell"; row 7,000 '<supdb::bytes::MmapBytes>::advise'; } >"$R/fx/base"
{ all; row 395,200 "${fell}_store"; row 7,000 '<supdb::bytes::MmapBytes>::advise'; } >"$R/fx/a60"
{ all; row 397,000 "${fell}_store"; row 7,000 '<supdb::bytes::MmapBytes>::advise'; } >"$R/fx/a61"
{ all; row 395,200 "${fell}_store"; } >"$R/fx/a62"
{ all; row 395,200 "$fell"; row 7,000 "${fell}_store"; row 7,000 '<supdb::bytes::MmapBytes>::advise'; } >"$R/fx/a63"
{ all; row 200,000 "${fell}_store"; row 195,200 "${fell}_file"; row 7,000 '<supdb::bytes::MmapBytes>::advise'; } >"$R/fx/a64"
{ all; row 395,200 '<supdb::blob::Blob>::open_store'; row 7,000 '<supdb::bytes::MmapBytes>::advise'; } >"$R/fx/a65"
for m in toggle whole; do
    [ "$(diffs a60 $m "$OWN")" = 0 ] && grep -q 'one gone, one new: supdb::bytes::MmapBytes::open, supdb::bytes::MmapBytes::open_store, held to the difference, +0.000' "$R/fx/a60.out" ||
        fail "A: $m: one function in the place of another was red, or not said to be: $(cat "$R/fx/a60.out")"
    for f in a61 a62 a63 a64 a65; do
        [ "$(diffs $f $m "$OWN")" = 1 ] && grep -q 'HOT GAINED: .*open_store ' "$R/fx/$f.out" ||
            fail "A: $m: $f, a new function that takes no other's place, was not red: $(cat "$R/fx/$f.out")"
    done
done
# A closure goes with its function, and a new function within the slack
# beside the two is not a second one.
{ all; row 395,200 "$fell"; row 9,000 "$fell::{closure#0}"; } >"$R/fx/base"
{ all; row 395,200 "${fell}_store"; row 9,000 "${fell}_store::{closure#0}"; } >"$R/fx/a66"
{ all; row 395,200 "${fell}_store"; row 12,000 "${fell}_store::{closure#0}"; } >"$R/fx/a67"
{ all; row 395,200 "${fell}_store"; row 9,000 "${fell}_store::{closure#0}"; row 60 '<supdb::bytes::MmapBytes>::tiny'; } >"$R/fx/a68"
for m in toggle whole; do
    for f in a66 a68; do
        [ "$(diffs $f $m "$OWN")" = 0 ] || fail "A: $m: $f, a function in the place of another, was red: $(cat "$R/fx/$f.out")"
    done
    [ "$(diffs a67 $m "$OWN")" = 1 ] && grep -q 'HOT GAINED: .*open_store::{closure#0}' "$R/fx/a67.out" ||
        fail "A: $m: a closure that gained was not red: $(cat "$R/fx/a67.out")"
done
# A function a line takes out, under a new name its line has too, and a hot
# one that came beside it: the hot one takes no place, whichever line it is.
{ all; row 900,000 '<supdb::db::Maint>::z_look'; } >"$R/fx/base"
{ all; row 900,000 '<supdb::db::Maint>::z_peek'; row 800,000 '<supdb::db::Maint>::price'; } >"$R/fx/a69"
for l in '@' '@a69: ' '!'; do
    printf '%s\n' 'supdb::db::Reader::read_all' "${l}supdb::db::Maint::z_peek" >"$hot"
    for m in toggle whole; do
        [ "$l$m" != @toggle ] || continue
        [ "$(diffs a69 $m "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Maint::price +8.000' "$R/fx/a69.out" ||
            fail "A: $m: a new function beside a renamed one the line \`$l\` takes out was not red: $(cat "$R/fx/a69.out")"
    done
done
# Nor does a hot one take the place of one a line takes out.
{ all; row 800,000 '<supdb::db::Maint>::price'; } >"$R/fx/a70"
printf '%s\n' 'supdb::db::Reader::read_all' '!supdb::db::Maint::z_look' >"$hot"
# Nor a closure the base has the place of another.
{ all; row 395,200 "$fell"; row 9,000 "$fell::{closure#0}"; row 1,000 "${fell}_store::{closure#0}"; } >"$R/fx/base71"
{ all; row 395,200 "${fell}_store"; row 10,000 "${fell}_store::{closure#0}"; } >"$R/fx/a71"
for m in toggle whole; do
    [ "$(diffs a70 $m "$OWN")" = 1 ] && grep -q 'HOT GAINED: supdb::db::Maint::price +8.000' "$R/fx/a70.out" ||
        fail "A: $m: a hot function new where one a line takes out went was not red: $(cat "$R/fx/a70.out")"
done
printf '%s\n' 'supdb::db::Reader::read_all' >"$hot"
mv "$R/fx/base71" "$R/fx/base"
for m in toggle whole; do
    [ "$(diffs a71 $m "$OWN")" = 1 ] && grep -q 'HOT GAINED: .*open_store::{closure#0}' "$R/fx/a71.out" ||
        fail "A: $m: a closure the base has took another's place: $(cat "$R/fx/a71.out")"
done
# A listing cut short of its program total: callgrind_annotate's default
# threshold leaves out the functions under it, and a cost added to one of
# them would read as nothing on both sides.
{ cat "$R/fx/base"; printf ' %s (100.0%%)  PROGRAM TOTALS\n' 10,000,001; } >"$R/fx/a17"
[ "$(diffs a17 toggle "$OWN")" = 1 ] && grep -q 'PARTIAL: the head side' "$R/fx/a17.out" ||
    fail "A: a listing whose functions fall short of its total was not red"
totalled "$R/fx/base" >"$R/fx/base.t"
st=0
python3 "$ROOT/scripts/cost-diff.py" "$R/fx/base.t" "$R/fx/base" 100000 "$hot" "$was" a18 toggle "$OWN" >"$R/fx/a18.out" || st=$?
[ "$st" = 1 ] && grep -q 'PARTIAL: the head side.*no PROGRAM TOTALS' "$R/fx/a18.out" ||
    fail "A: a listing with no program total was not red"
st=0
python3 "$ROOT/scripts/cost-diff.py" "$R/fx/base.t" "$R/fx/base.t" 100000 "$hot" "$was" a27 timed "$OWN" >"$R/fx/a27.out" || st=$?
[ "$st" = 2 ] || fail "A: a mode the comparator does not know was not refused"
echo "cost-red: A ok"
}

# The scratch copy: this tree's files as they stand, committed or not.
copy() { # dest
    mkdir -p "$1"
    (cd "$ROOT" && git ls-files -co --exclude-standard -- . ':!scratch' ':!bench/runs' ':!docs/figures' |
        tar -cf - -T -) | (cd "$1" && tar -xf -)
}
edit() { # file old new: replace the one occurrence, in the file or a part of its module, or fail
    python3 "$ROOT/scripts/edit.py" "$1" "$2" "$3" || fail "the edit of $1 did not apply"
}
# Every step's copy is made at $R/h and removed when the step ends; the job
# builds both its sides at the count's fixed paths whatever the copy's.
# S, B, T and C count copies of this tree against HEAD, so the engine and the
# suite in the tree have to be HEAD's: an uncommitted change to either would
# read as the job's fault in S and hide behind it in B.
anchored() { [ -n "${COST_RED_ANCHORS:-}" ]; }
same_as_head() {
    anchored && return 0
    git -C "$ROOT" diff --quiet HEAD -- src Cargo.toml Cargo.lock bench/src bench/Cargo.toml bench/Cargo.lock ||
        fail "$1: the engine or the suite differs from HEAD in the tree; commit it, or count it with cost.sh"
}
job() { # copy step [probe] -> the job's exit status; its output in $R/<step>.log
    if anchored; then
        echo anchored
        return 0
    fi
    st=0
    env -u COST_TARGET -u COST_BASE_TARGET -u COST_HEAD_TARGET COST_DIR="$R/w" COST_HEAD="$1" \
        sh "$ROOT/scripts/cost.sh" HEAD "${3:-read}" >"$R/$2.log" 2>&1 || st=$?
    echo "$st"
}
shown() { # step: the job's output, kept past the cleanup
    sed "s/^/  $1| /" "$R/$1.log"
}

step_S() {
same_as_head S
# S. The tree against itself.
copy "$R/h"
st=$(job "$R/h" S)
shown S
[ "$st" = 0 ] || fail "S: the job exited $st over the tree against itself"
tail -1 "$R/S.log" | grep -qx 'cost: green' || fail "S: the verdict line is not cost: green"
[ -s "$R/w/out/bin-base.sha256" ] && cmp -s "$R/w/out/bin-base.sha256" "$R/w/out/bin-head.sha256" ||
    fail "S: the tree against itself built probe binaries that differ between the sides"
grep -q '^== read (toggle)' "$R/S.log" && grep -q 'on no line), 0 of them moved, ' "$R/S.log" ||
    fail "S: the tree against itself moved a hot function under the toggle"
# Counted under SUPDB_IDLE_SLEEP=off on both sides, by the probe's line at
# its end; and the line is the switch's: the probe run natively without it
# prints none.
for side in base head; do
    grep -qx 'supdb-idle off=1 sleeps=0' "$R/w/out/$side.read.vg" ||
        fail "S: the $side read probe did not count with its store's threads kept awake"
done
probe=/tmp/supdb-cost/t/release/examples/read_only
[ -x "$probe" ] || fail "S: no read probe at $probe to run without the switch"
! (cd "$R" && env -u SUPDB_IDLE_SLEEP "$probe" supdb 2000 1 n-none 2>&1) | grep -q '^supdb-idle ' ||
    fail "S: without SUPDB_IDLE_SLEEP the read probe's store still printed the switch's line"
echo "cost-red: S ok"
rm -rf "$R/h"
}

step_B() {
same_as_head B
# B. A load and a branch at the top of the point read.
copy "$R/h"
edit "$R/h/src/db.rs" \
    '        let _entered = self.entered();
        self.read_all_in::<F, false>(key, f)' \
    '        if std::hint::black_box(&self.shared.pager).is_some() {
            std::hint::black_box(());
        }
        let _entered = self.entered();
        self.read_all_in::<F, false>(key, f)'
st=$(job "$R/h" B)
if anchored; then echo "cost-red: B's edits apply"; rm -rf "$R/h"; return 0; fi
shown B
[ "$st" = 1 ] || fail "B: the job exited $st over a read that pays a load and a branch"
tail -1 "$R/B.log" | grep -qx 'cost: RED' || fail "B: the verdict line is not cost: RED"
grep -q 'HOT GAINED: ' "$R/B.log" || fail "B: no hot function was reported"
echo "cost-red: B ok"
rm -rf "$R/h"
}

step_W() {
same_as_head W
# W. A clear read that pays work in the build with the cipher alone.
copy "$R/h"
edit "$R/h/src/db.rs" \
    '        let _entered = self.entered();
        self.read_all_in::<F, false>(key, f)' \
    '        #[cfg(feature = "cipher")]
        for i in 0..64u32 {
            std::hint::black_box(i);
        }
        let _entered = self.entered();
        self.read_all_in::<F, false>(key, f)'
st=$(job "$R/h" W)
if anchored; then echo "cost-red: W's edits apply"; rm -rf "$R/h"; return 0; fi
shown W
[ "$st" = 1 ] || fail "W: the job exited $st over a clear read that pays work in the build with the cipher"
tail -1 "$R/W.log" | grep -qx 'cost: RED' || fail "W: the verdict line is not cost: RED"
grep -q '^== whole read: .*CIPHER GAINED, RED' "$R/W.log" || fail "W: the whole read was not reported red"
grep -q 'HOT GAINED: ' "$R/W.log" && fail "W: the count by function read the base against a head it does not differ from"
echo "cost-red: W ok"
rm -rf "$R/h"
}

step_T() {
same_as_head T
# T. A cost in the load the point-read probe makes before its toggle.
copy "$R/h"
edit "$R/h/src/db.rs" \
    '    pub fn commit(&mut self) -> crate::Result<()> {
        let _op = self.op();' \
    '    pub fn commit(&mut self) -> crate::Result<()> {
        for i in 0..1000u32 {
            std::hint::black_box(i);
        }
        let _op = self.op();'
st=$(job "$R/h" T)
if anchored; then echo "cost-red: T's edits apply"; rm -rf "$R/h"; return 0; fi
shown T
[ "$st" = 0 ] || fail "T: the job exited $st over a cost the point read's probe pays outside its toggle"
tail -1 "$R/T.log" | grep -qx 'cost: green' || fail "T: the verdict line is not cost: green"
echo "cost-red: T ok"
rm -rf "$R/h"
}

step_G() {
# G. The group passes on each script's failure, and stops at cost-red's.
# The inner runs make their own directories: one named by the caller here
# would be emptied under this run.
st=0
env -u COST_RED_DIR -u COST_DIR COST_RED_STEPS=no_such_step COST_PROBES=no_such_probe \
    sh "$ROOT/scripts/check.sh" cost >"$R/G1.log" 2>&1 || st=$?
shown G1
[ "$st" != 0 ] && grep -q 'cost-red: no step no_such_step' "$R/G1.log" ||
    fail "G: the group exited $st where cost-red.sh failed"
grep -q 'cost: no probe' "$R/G1.log" && fail "G: the group ran cost.sh after cost-red.sh failed"
st=0
env -u COST_RED_DIR -u COST_DIR COST_RED_STEPS=A COST_PROBES=no_such_probe \
    sh "$ROOT/scripts/check.sh" cost >"$R/G2.log" 2>&1 || st=$?
shown G2
[ "$st" != 0 ] && grep -q 'cost: no probe no_such_probe' "$R/G2.log" ||
    fail "G: the group exited $st where cost.sh failed"
# A BASE that names no commit is refused by name before anything is made.
st=0
env -u COST_DIR sh "$ROOT/scripts/cost.sh" cost-red-no-such-ref seal >"$R/G3.log" 2>&1 || st=$?
shown G3
[ "$st" = 2 ] && grep -q "BASE 'cost-red-no-such-ref' names no commit" "$R/G3.log" ||
    fail "G: cost.sh exited $st over a BASE that names no commit"
# A target of the caller's is refused by name before anything is made.
for v in COST_TARGET COST_HEAD_TARGET COST_BASE_TARGET; do
    st=0
    env -u COST_DIR -u COST_TARGET -u COST_HEAD_TARGET -u COST_BASE_TARGET "$v=$R/no-such-target" \
        sh "$ROOT/scripts/cost.sh" HEAD seal >"$R/G4.log" 2>&1 || st=$?
    shown G4
    [ "$st" = 2 ] && grep -q 'COST_TARGET, COST_BASE_TARGET and COST_HEAD_TARGET are gone' "$R/G4.log" &&
        [ ! -e "$R/no-such-target" ] || fail "G: cost.sh exited $st where $v was set"
done
# A count beside one that holds the build's lock is refused before it makes
# anything.
mkdir -p /tmp/supdb-cost
st=0
flock -n /tmp/supdb-cost/lock env -u COST_TARGET -u COST_HEAD_TARGET -u COST_BASE_TARGET COST_DIR="$R/g5" \
    sh "$ROOT/scripts/cost.sh" HEAD seal >"$R/G5.log" 2>&1 || st=$?
shown G5
[ "$st" = 2 ] && grep -q 'another count holds /tmp/supdb-cost/lock' "$R/G5.log" && [ ! -e "$R/g5" ] ||
    fail "G: cost.sh exited $st beside a count that holds the build's lock"
# The group's halves, a job's each in CI, where their own script fails.
st=0
env -u COST_RED_DIR -u COST_DIR COST_RED_STEPS=no_such_step \
    sh "$ROOT/scripts/check.sh" cost-red >"$R/G6.log" 2>&1 || st=$?
shown G6
[ "$st" != 0 ] && grep -q 'cost-red: no step no_such_step' "$R/G6.log" ||
    fail "G: the group's red half exited $st where cost-red.sh failed"
st=0
env -u COST_RED_DIR -u COST_DIR COST_PROBES=no_such_probe \
    sh "$ROOT/scripts/check.sh" cost-count >"$R/G7.log" 2>&1 || st=$?
shown G7
[ "$st" != 0 ] && grep -q 'cost: no probe no_such_probe' "$R/G7.log" ||
    fail "G: the group's count exited $st where cost.sh failed"
grep -q '^cost: the red input is not run here: it is the group cost-red' "$R/G7.log" ||
    fail "G: the group's count did not say where its red input runs"
echo "cost-red: G ok"
}

step_V() {
same_as_head V
# V. The suite's code a toggle counts through, changed on one side.
copy "$R/h"
edit "$R/h/bench/src/engines.rs" \
    '    r.read_all(key, |v| n += consume(v))' \
    '    r.read_all(key, |v| n += v.len())'
st=$(job "$R/h" V)
if ! anchored; then
shown V
[ "$st" = 2 ] || fail "V: the job exited $st over a suite whose per-read code differs from the base's"
grep -q "the suite's \`fn supdb_get(\` differs" "$R/V.log" || fail "V: the suite's change was not named"
grep -q 'Compiling' "$R/w/out/build-base.log" 2>/dev/null && fail "V: the job built before it refused"
fi
rm -rf "$R/h"
# An attribute is the item's: the sink taken out of line is a step of every
# read added in the suite.
copy "$R/h"
edit "$R/h/bench/src/engines.rs" '#[inline]
fn consume(' '#[inline(never)]
fn consume('
st=$(job "$R/h" V2)
if anchored; then echo "cost-red: V's edits apply"; rm -rf "$R/h"; return 0; fi
shown V2
[ "$st" = 2 ] && grep -q "the suite's \`fn consume(\` differs" "$R/V2.log" ||
    fail "V: the job exited $st over a suite whose sink changed its attribute"
echo "cost-red: V ok"
rm -rf "$R/h"
}

step_U() {
same_as_head U
# U. A load and a branch at the top of a function out of line, once a
# scan, on no line of the list.
copy "$R/h"
edit "$R/h/src/db.rs" \
    'fn install_ahead(&self, unsealed: &Snapshot) {
' \
    'fn install_ahead(&self, unsealed: &Snapshot) {
        if std::hint::black_box(&self.shared.pager).is_some() {
            std::hint::black_box(());
        }
'
grep -q '^supdb::db::Reader::install_ahead$' "$ROOT/scripts/cost-hot.txt" && hotted=1 || hotted=0
st=$(job "$R/h" U scan)
if anchored; then echo "cost-red: U's edits apply"; rm -rf "$R/h"; return 0; fi
shown U
[ "$st" = 1 ] || fail "U: the job exited $st over a scan that pays a load and a branch"
tail -1 "$R/U.log" | grep -qx 'cost: RED' || fail "U: the verdict line is not cost: RED"
grep -q 'HOT GAINED: supdb::db::Reader::install_ahead ' "$R/U.log" || fail "U: the gain was not reported in install_ahead"
[ "$hotted" = 0 ] || fail "U: install_ahead is on a line of the list, so U holds the list and not the toggle"
echo "cost-red: U ok"
rm -rf "$R/h"
}

step_K() {
same_as_head K
# K. A step of every key in a helper of its own, on no line, in the
# ordered load's append to its run, the one step of every key a run's
# lean commit leaves: a probe with no toggle holds every function of the
# engine, and a new one most of all.
copy "$R/h"
edit "$R/h/src/db.rs" \
    '                let mem = self.r.mem();
                if let Err(e) = mem.append_ordered(self.wkey.writing(), key, value) {' \
    '                let mem = self.r.mem();
                cost_red_step(key.len());
                if let Err(e) = mem.append_ordered(self.wkey.writing(), key, value) {'
printf '\n/// cost-red step K: a step of every key, out of line.\n#[inline(never)]\nfn cost_red_step(i: usize) {\n    std::hint::black_box(i);\n}\n' >>"$R/h/src/db.rs"
st=$(job "$R/h" K load_durable)
if anchored; then echo "cost-red: K's edits apply"; rm -rf "$R/h"; return 0; fi
shown K
[ "$st" = 1 ] || fail "K: the job exited $st over an ordered load that pays a helper a key"
tail -1 "$R/K.log" | grep -qx 'cost: RED' || fail "K: the verdict line is not cost: RED"
grep -q 'HOT GAINED: supdb::db::cost_red_step ' "$R/K.log" || fail "K: the gain was not reported in the new helper"
echo "cost-red: K ok"
rm -rf "$R/h"
}

step_D() {
same_as_head D
# D. An open whose drops the count's own instrument undoes.
copy "$R/h"
edit "$R/h/src/db/vault.rs" 'libc::PROT_NONE' 'libc::PROT_READ'
st=$(job "$R/h" D merge)
if anchored; then echo "cost-red: D's edit applies"; rm -rf "$R/h"; return 0; fi
shown D
[ "$st" = 1 ] || fail "D: the job exited $st over opens that copy what they had dropped"
tail -1 "$R/D.log" | grep -qx 'cost: RED' || fail "D: the verdict line is not cost: RED"
grep -q ':supdb::db::vault::copied_anew ' "$R/w/out/head.merge.self" || fail "D: the head's opens copied no file"
grep -q ':supdb::db::vault::copied_anew ' "$R/w/out/base.merge.self" && fail "D: the base's opens copied a file"
grep -q 'HOT GAINED: ' "$R/D.log" || fail "D: the verdict was not of a function that gained"
echo "cost-red: D ok"
rm -rf "$R/h"
}

step_C() {
same_as_head C
# C. The probe changed and the engine not.
copy "$R/h"
edit "$R/h/bench/examples/read_only.rs" \
    'fn main() {' \
    'fn main() {
    // cost-red step C: the whole probe twice, the engine untouched.
    real_main();
    real_main();
}

fn real_main() {'
st=$(job "$R/h" C)
if anchored; then echo "cost-red: C's edits apply"; rm -rf "$R/h"; return 0; fi
shown C
[ "$st" = 0 ] || fail "C: the job exited $st over a probe that changed with the engine untouched"
tail -1 "$R/C.log" | grep -qx 'cost: green' || fail "C: the verdict line is not cost: green"
echo "cost-red: C ok"
rm -rf "$R/h"
}

step_Q() {
same_as_head Q
# Q. A load and a branch at the top of the sequence lock's copy, which the
# shared table's read and its overwrite in place both make.
copy "$R/h"
edit "$R/h/src/db.rs" \
    '    unsafe {
        if len > 64 {
            asm!(' \
    '    unsafe {
        if std::hint::black_box(len) == usize::MAX {
            std::hint::black_box(());
        }
        if len > 64 {
            asm!('
st=$(job "$R/h" Q "shared_read shared_update")
if anchored; then echo "cost-red: Q's edits apply"; rm -rf "$R/h"; return 0; fi
shown Q
[ "$st" = 1 ] || fail "Q: the job exited $st over a copy that pays a load and a branch"
tail -1 "$R/Q.log" | grep -qx 'cost: RED' || fail "Q: the verdict line is not cost: RED"
grep -q 'HOT GAINED: supdb::db::Reader::read_shared_records ' "$R/Q.log" ||
    fail "Q: the gain was not reported in the shared read"
# The overwrite's function is the handle's write, or the put it is inlined
# into where the compiler leaves it no symbol (scripts/cost-hot.txt).
over=$(sed -n 's/.*HOT GAINED: supdb::db::Reader::\(write_shared\|put\) .*/\1/p' "$R/Q.log" | head -1)
[ -n "$over" ] || fail "Q: the gain was not reported in the overwrite"
echo "cost-red: Q: the overwrite's gain is under Reader::$over"
echo "cost-red: Q ok"
rm -rf "$R/h"
}

step_R() {
# R. A probe laid out where valgrind reads no symbols, and the link that
# leaves it none of that layout.
r="$R/relro"
mkdir -p "$r"
gen() { # pad -> $r/p.rs
    cat >"$r/p.rs" <<RS
thread_local!(static PAD: [u8; $1] = const { [1u8; $1] });
#[inline(never)]
fn work(n: u64) -> u64 {
    let mut s = 0u64;
    for i in 0..n {
        s = s.wrapping_mul(31).wrapping_add(i ^ PAD.with(|p| p[(i as usize) % p.len()] as u64));
    }
    s
}
fn main() {
    let n: u64 = std::env::args().nth(1).map_or(1000, |a| a.parse().unwrap());
    println!("{}", work(n));
}
RS
}
mk() { # out [link flag]: built by the repository's toolchain
    (cd "$ROOT" && rustc -O ${2:+-C "link-arg=$2"} -o "$r/$1" "$r/p.rs") >"$r/$1.log" 2>&1 ||
        { python3 "$ROOT/scripts/said.py" "$r/$1.log"; fail "R: the program did not build; see $r/$1.log"; }
}
# The writable segments as (vaddr, file offset end) and RELRO's end.
layout() { # binary -> `relro_file_end%page data_vaddr%page writable_loads`
    readelf -lW "$1" | python3 -I -c '
import sys
rw, relro = [], None
for l in sys.stdin:
    p = l.split()
    if p and p[0] == "LOAD" and p[-2] == "RW":
        rw.append(int(p[2], 16))
    if p and p[0] == "GNU_RELRO":
        relro = (int(p[1], 16) + int(p[4], 16)) % 4096
print("none" if relro is None else relro, rw[-1] % 4096 if rw else "none", len(rw))'
}
read_syms() { # binary -> 1 where valgrind read its symbols and the toggle counted
    valgrind -v --tool=callgrind --callgrind-out-file="$r/cg.out" --collect-atstart=no \
        --toggle-collect='p::work' "$1" 100000 >/dev/null 2>"$r/vg.log" ||
        { python3 "$ROOT/scripts/said.py" "$r/vg.log"; fail "R: valgrind failed; see $r/vg.log"; }
    if grep -q "Reading syms from $1\$" "$r/vg.log" &&
        callgrind_annotate --auto=no --inclusive=no "$r/cg.out" | grep -q 'p::work'; then
        echo 1
    else
        echo 0
    fi
}
pad=8
fit=""
for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    gen "$pad"
    mk on
    set -- $(layout "$r/on")
    if [ "$1" = 0 ]; then
        fit=$pad
        break
    fi
    pad=$((pad + 4096 - $1))
done
[ -n "$fit" ] || fail "R: no padding laid RELRO's file bytes to end on a page"
[ "$2" = 0 ] && [ "$3" = 2 ] ||
    fail "R: the fitted program's data segment is not on the page RELRO ends at ($*)"
[ "$(read_syms "$r/on")" = 0 ] ||
    fail "R: valgrind read the symbols of a program whose data segment begins where RELRO ends, so the step no longer shows the layout it guards"
link=$(sh "$ROOT/scripts/cost.sh" --probe-link)
[ -n "$link" ] || fail "R: cost.sh named no probe link"
mk off_flag "$link"
set -- $(layout "$r/off_flag")
[ "$1" = none ] && [ "$3" = 1 ] || fail "R: linked with $link the program still has RELRO or two writable segments ($*)"
[ "$(read_syms "$r/off_flag")" = 1 ] || fail "R: linked with $link valgrind read no symbols of the program"
gen 8
mk off_page
set -- $(layout "$r/off_page")
[ "$2" != 0 ] || fail "R: the control's data segment is on a page boundary too"
[ "$(read_syms "$r/off_page")" = 1 ] || fail "R: valgrind read no symbols of the program off the page, RELRO kept"
echo "cost-red: R ok (padding $fit)"
rm -rf "$r"
}

step_H() {
# H. A count the device has a say in, and a name that finds nothing.
helper() { # name old new probe said
    cp "$ROOT/scripts/cost.sh" "$R/$1.sh"
    edit "$R/$1.sh" "$2" "$3"
    st=0
    env -u COST_TARGET -u COST_BASE_TARGET -u COST_HEAD_TARGET COST_DIR="$R/w" \
        sh "$R/$1.sh" HEAD "$4" >"$R/$1.log" 2>&1 || st=$?
    shown "$1"
    [ "$st" = 2 ] && grep -q "$5" "$R/$1.log" || fail "H: $1: the job exited $st"
    [ ! -e "$R/w/out/head.$4.self" ] || fail "H: $1: the head was counted all the same"
}
helper H1 'BUFFERED=10000' 'BUFFERED=100000' load_buffered \
    "base load_buffered started the segment writer's helper thread"
helper H2 "grep -c 'WriterHelper>::spawn'" "grep -c 'NoSuchThread>::spawn'" load_durable \
    "base load_durable names no start of the segment writer's helper thread"
echo "cost-red: H ok"
}

step_E() {
# E. One count whatever shell and directory it is made from.
e="$R/place"
mkdir -p "$e/a" "$e/a-directory-of-a-longer-name-than-the-other-by-some-way"
probed() { # name: the scan's probe of the tree at $R/h, built as the count's
    (cd "$R/h/bench" && CARGO_TARGET_DIR=/tmp/supdb-cost/t cargo rustc --release --example lag0_probe -- \
        -C "link-arg=$(sh "$ROOT/scripts/cost.sh" --probe-link)") >"$e/$1.log" 2>&1 ||
        { python3 "$ROOT/scripts/said.py" "$e/$1.log"; fail "E: the probe did not build; see $e/$1.log"; }
    cp /tmp/supdb-cost/t/release/examples/lag0_probe "/tmp/supdb-cost/red-$1"
}
counts() { # script probe directory pad -> the listing, by function, at $e/said
    pads=$(printf "%0$4d" 0)
    slashes=$(echo "$pads" | tr 0 /)
    (cd "$e/$3" && TMPDIR="$e/$3$slashes" PADDING=$pads sh "$1" --counted "$e/run" \
        'supdb_bench::engines::supdb_range' "/tmp/supdb-cost/red-$2" supdb-nocachezstride 100000 1) ||
        { python3 "$ROOT/scripts/said.py" "$e/run.vg"; fail "E: the probe did not run"; }
    callgrind_annotate --auto=no --inclusive=no --threshold=100 "$e/run.out" |
        grep -E '^ *[0-9,]+ \(' >"$e/said"
    grep -q 'supdb' "$e/said" || fail "E: the listing names nothing of the engine's"
}
copy "$R/h"
if [ -d "$ROOT/bench/vendor/faster/src" ]; then
    rm -rf "$R/h/bench/vendor/faster"
    cp -R "$ROOT/bench/vendor/faster" "$R/h/bench/vendor/faster"
fi
probed page
# An entry more where the stack begins at an odd multiple of sixteen bytes: the
# kernel lays the variables' strings above it, so sixteen bytes of them move it
# from the one to the other, whatever the build.
edit "$R/h/bench/examples/lag0_probe.rs" 'e.range(kb, len)' 'e.range(kb, len + {
                    unsafe extern "C" {
                        static environ: *const u8;
                    }
                    (unsafe { environ } as usize >> 4) & 1
                })'
probed deep
edit "$R/h/bench/examples/lag0_probe.rs" 'HEAP_LEAST: usize = 4096' 'HEAP_LEAST: usize = 1'
probed loose
cp "$ROOT/scripts/cost.sh" "$e/env.sh"
edit "$e/env.sh" 'env -i PATH=/usr/bin:/bin TMPDIR=' 'env TMPDIR='
cp "$ROOT/scripts/cost.sh" "$e/tmpdir.sh"
edit "$e/tmpdir.sh" 'PATH=/usr/bin:/bin TMPDIR="$RUN/tmp"' 'PATH=/usr/bin:/bin TMPDIR="$TMPDIR"'
if (counts "$ROOT/scripts/cost.sh" loose a 1) >"$e/loose" 2>&1; then
    fail "E: the probe ran over a heap whose blocks lie anywhere in a page"
fi
grep -q "a block's place in its page" "$e/loose" || { cat "$e/loose"; fail "E: the probe over a loose heap did not say what was wrong"; }
for script in tmpdir env; do
    counts "$e/$script.sh" deep a 1
    cp "$e/said" "$e/held"
    counts "$e/$script.sh" deep a 17
    ! cmp -s "$e/held" "$e/said" || fail "E: sixteen bytes more of what $script.sh lets in did not move the count"
done
long=a-directory-of-a-longer-name-than-the-other-by-some-way
for probe in deep page; do
    counts "$ROOT/scripts/cost.sh" "$probe" a 1
    cp "$e/said" "$e/held"
    for at in "a 17" "$long 1000"; do
        # shellcheck disable=SC2086
        counts "$ROOT/scripts/cost.sh" "$probe" $at
        if ! diff "$e/held" "$e/said" >"$e/parted"; then
            head -10 "$e/parted"
            fail "E: $probe: another environment and directory moved the count"
        fi
    done
done
rm -rf "$R/h" "$e" /tmp/supdb-cost/red-page /tmp/supdb-cost/red-deep /tmp/supdb-cost/red-loose
echo "cost-red: E ok"
}

# Every step, the quick ones first. tests/source.rs holds this list to the
# steps above, and the legs of .github/workflows/cost.yml to both.
STEPS="A G R V S B W U K T C Q H E D"
# The steps with no edit of the tree have nothing to anchor.
anchored && default="V B W U K T C Q" || default=$STEPS
for step in ${COST_RED_STEPS:-$default}; do
    case " $STEPS " in
    *" $step "*) "step_$step" ;;
    *) fail "no step $step" ;;
    esac
done
echo "cost-red: ok"
