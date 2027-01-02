#!/bin/sh
# The lock-free protocols under the model checker, run by the `loom` group
# of scripts/check.sh: the lib built with `--cfg loom`, under which the
# atomics of the pins, the retire lists, the state pointer's publish and a
# shared table's stripes are loom's (src/sync.rs), and the models of
# src/db/loom_models.rs and the cache's of src/db/pager.rs explored, each
# required by name to pass.
#
#   sh scripts/loom.sh           # prints `loom: ok (...)`
#
# Then each model's red input: a copy of the tree with the mutant that
# breaks the protocol it holds, in which that model has to fail with the
# words its assertion or loom's check gives. A model that passes over its
# mutant has shown nothing about the tree:
#   the pin           its store a release (`Readers::pin_at`): a reader whose
#                     pin the sweep reads past reads a state the sweep
#                     frees, a read beside the free that nothing orders
#                     (loom's check of the state's cell);
#   the look at reads a quiet sweep's look at the pins gone, or its sweep
#                     after the look (`sweep_quiet_lists`): a handle's read,
#                     whose leave sweeps nothing, holds a state past the
#                     sweep and leaves it behind as the thread sleeps;
#   the wake          a retirement's read of the quiet thread's flag
#                     answering no (`asleep_seen`): a state retired after
#                     the quiet sweep read the list empty, which the
#                     reader's leave read past too, waits for a sweep that
#                     never comes;
#   the publish       the compare-and-swap an unconditional swap
#                     (`publish_over`): two publishers both replace the
#                     state one of them read, which is retired twice;
#   a snapshot's end  the end left in the slot by a release
#                     (`Readers::unpin_snapshot`): the pin of the slot's next
#                     snapshot stands under it, and the sweep frees the state
#                     that one loaded;
#                     and its store as it is taken away a release
#                     (`Readers::reopen_at`): the operation loads what a
#                     sweep that read the end still there frees;
#   a move            the pin read after the state it is for
#                     (`Readers::pin_over`): a retirement between the two
#                     is tagged at the pin, and the sweep frees the state;
#                     its end read before that state: one published between
#                     the two is past the end, and freed the same;
#                     and the sweep after the move gone
#                     (`move_and_sweep`): what the operation held beside
#                     its snapshot stands with the snapshot;
#   a look's pin      its store a release (`Readers::pin_at`): the quiet
#                     sweep reads past a snapshot's look, whose end sweeps
#                     nothing, and sleeps on what it holds;
#   a cursor's going  the end said gone with the first of two cursors, and
#                     with the last but not taken out of the slot
#                     (`cursor_end_gone`): a look under the handle's own
#                     pin at a word replaced past its end reads what the
#                     sweep, which found the end, freed;
#   a stripe's hold   the reader's second reading of the lock gone
#                     (`seq_kept`), and the writer's test for a hold taken
#                     gone (`shared_try`): a torn copy kept, two holds at
#                     once;
#   a reader's hold   the stripe not taken for the copy past the tries
#                     (`read_again`): a torn copy kept;
#   beside it         another reader's hold read as a writer's where a copy
#                     begins, and where it ends (`read_again`): no copy made
#                     beside one is kept; and a writer's hold marked as a
#                     reader's (`shared_try`): a torn copy kept;
#   given back        a stripe given back unchanged with a relaxed store
#                     (`shared_unlock`): the next hold writes beside what
#                     this one read, and a reader that takes the change's
#                     number from this hold's word misses the change;
#   the flag raised   the quiet side's flag a release (`raise_asleep`): the
#                     wake's pair with no fence on the quiet side, whose
#                     sweep reads the list empty while the retirement reads
#                     the flag down;
#   the pin in a chunk the pin's store a release (`Readers::pin_at`), against
#                     the grown table's model: what orders a pin in a chunk
#                     made beside a sweep is the pin's own store and its
#                     read of the epoch again, and the sweep's bump; the
#                     chunk's publish and the walk's read of `grew` are
#                     each passed by a mutant that weakens them alone
#                     (below);
#   a later sweep     its count relaxed and its take of the list an acquire
#                     (`RetireList::sweep`): the sweep that found the list
#                     taken leaves its part to the holder without a count
#                     the holder reads after its put back, and the item
#                     stands. The count read after the put back weakened
#                     alone passes: the holder's splice reads the later
#                     sweep's take of the head, a release while the take
#                     is sequentially consistent, and the count before it;
#   a pin asked first a sweep's look for the pin that stood at the last one
#                     taken before the sweep is counted
#                     (`RetireList::sweep`): two leaves each read
#                     the other's pin standing and the item stands;
#   a pin with an end what a sweep kept believed of a pin with an end that
#                     is not asked for (`RetireList::kept_stands`): each of
#                     two releases leaves the item to the other; and
#                     believed of a list that has grown: what was
#                     published past the end waits for the snapshot;
#   a take back       the sweep after it gone (`RetireList::take_back`): the
#                     leave's sweep found the list in the take's hands and
#                     left its part, and the item it held stands;
#   the birth         an item taken back whatever it was retired as published
#                     at (`RetireList::take_back`): retired again by its
#                     later owner's birth it is past the end of the snapshot
#                     that reads it, and the next sweep frees it;
#   given             the close's look at what was handed over before it
#                     says it closes (`Freer::close`): what is handed over
#                     between them is left to a thread that is gone;
#   a close           the flag relaxed and the bump relaxed at a scan's close
#                     (`close_to_writes`): a write that read the table open
#                     beside a close that read its pin out. The flag
#                     weakened alone passes: the bump is the close's fence;
#   in-flight         a write's mark of itself in flight gone
#                     (`write_begins`): the freeze finds nothing out while
#                     the write read the table open;
#   nests             the fence of a write made inside a read gone
#                     (`write_nests`): the mark is a store that no pin's
#                     fence follows, so the write reads the table open
#                     while the freeze reads the mark not yet there;
#   own               the same mark of the writer's own write a release
#                     (`own_write_begins`), its pin older than it as well;
#   the look          the upkeep's look's store a release (`look_stands`):
#                     the look reads the state before a publish's swap
#                     while the publish reads the position before the look;
#   the stop          the stop's answer put where the slot is empty and not
#                     swapped in over the error that waits (`stop_over`): a
#                     commit takes the merge's error, reads the flag still
#                     unset, and the slot is empty behind it;
#   the stop's order  the answer swapped in before the flag is raised: a
#                     commit takes the answer and reads the flag unset;
#   the filing        the waiter taken before what is filed is told
#                     (`tell_and_take`): a commit names itself behind the
#                     swap, reads the old count and waits for a word
#                     already given;
#   the refusal       a failed piece's bit set before the damage is kept
#                     (`flatindex::refuse_piece`), and the bit read with
#                     nothing acquired (`flatindex::piece_refused`): a read
#                     refused the piece finds no damage at its end;
#   the mark          the count that names a commit's mark stored relaxed
#                     (`CommitMarks::put`): a read under the mark a dropped
#                     batch moved finds the head it had put back before;
#   leaving           the word set after the cut (`cut_leaving`): a read under
#                     `Isolation::Dirty` loads the cut length and then the
#                     word not yet set;
#   leaving-read      the word read before the length (`unless_leaving`): the
#                     cut comes between the two;
#   dropping          the word that a batch is being dropped, or a read's that
#                     it holds one, stored short of sequentially consistent
#                     (`drop_unread`, `takes_staged`): each misses the other;
#   dropping-kept     the word cleared where a read holds the batch, which
#                     then stays in the table: the next read takes the batch
#                     that the one before it, under the word, was without;
#   the telling       the fence before a fill's telling gone
#                     (`pager::tell`): the fill reads the flag still set
#                     while the evictor's look reads the count without it;
#   the lend          each hand-over of the writer's upkeep weakened, and each
#                     of its looks gone (`lend_*`, `waiter_*`): the cell
#                     taken unordered or by both sides, or a side asleep past
#                     the commit or the pass it waits for;
#   the set           the fence after an envelope's set gone
#                     (`pager::back_then_around`): the set reads the advice
#                     word unwritten while the advice reads no envelope.
#                     The advice's side keeps its own fence: the pair
#                     fenced on one side only, which the memory model does
#                     not order;
#   held again        the hold's store a release (`Readers::page_pin_at`): the
#                     evictor reads the slot still holding nothing, and frees
#                     a unit the read found lent from;
#   held not heard    the evictor's look passing over what a slot says it
#                     holds (`Readers::oldest_lent`);
#   given up          a slot's word that it holds nothing a relaxed store
#                     (`Readers::page_set_at`): the free is not ordered after
#                     the read before it.
# Two mutants of the wake's pair survive and are not red inputs: the
# push's count weakened to relaxed (`RetireList::push`) and the
# retirement's read of the flag weakened (`asleep_seen`). The sweep that
# follows every push makes sequentially consistent read-modify-writes,
# each followed by a fence under the mapping below, and the quiet side's
# store of the flag fences, so the pair is fenced whatever those two
# accesses' own orderings; so it is on x86-64 (locked instructions) and
# on ARM (a store-release no later load-acquire passes). The language
# model needs both, and both stay sequentially consistent; the wake taken
# away is the mutant that holds the pair. So it is with the pair a
# snapshot's release (its unpin, then its read of the lists) and the
# quiet sweep's look (the push, then its read of the pins) make: the
# release's unpin weakened to a release, and the look's reads and the
# push weakened to relaxed, each survive the snapshot model, since the
# release clears its flag with a sequentially consistent store just
# before the unpin, a fence under the mapping and on x86-64. The pair is
# held on the processors by db::quiet_litmus, whose release case the
# test group's native ARM legs run, where neither fence is there.
# A third survives the grown table's model and is no red input either:
# `Grown::grew`'s read weakened to an acquire. The chunk's publish is a
# sequentially consistent store and the walk reads `grew` after its bump's
# read-modify-write, and under the mapping below each of those is followed
# by a sequentially consistent fence, so the acquire reads the chunk
# whatever its own ordering; on x86-64 a load is the same instruction, and
# on ARMv8 an acquire load is not moved before an earlier release (RCsc).
# The language model needs the read sequentially consistent, and it stays
# so; the walk past the array taken away is the mutant that holds the
# model (`walk`).
# Of a stripe's word one survives: a reader that begins a copy beside a
# writer's hold as beside a reader's (`seq_word`), whose look at the copy's end
# (`seq_kept`) finds the word another and throws the copy away.
# Of the lend's word these survive. The acquire of the lend's swap and of the
# take back's: the writer had the cell already, or read the word by an
# acquire just before. The orderings of the sleep's bit, which hands nothing
# over. And two loom cannot show, whose read-modify-writes read the newest
# value always: the ask's (`lend_wants`) and the acquire of the pass's end
# (`lend_back`), by which the waiter named before the ask is in its slot for
# the look after the end.
# The copies stand under target/loom-red, so cargo reads the configuration
# the tree's builds read, and are removed at the end.
#
# Under loom a `SeqCst` store or read-modify-write is followed by a `SeqCst`
# fence (src/sync.rs says why, and what that can hide). The reader table's
# `asym_pins` arm is not modelled: the table is made with the pins
# fencing.
#
# Every warning is an error: the build's RUSTFLAGS carry `-D warnings`.
set -u
root="$(cd "$(dirname "$0")/.." && pwd -P)"
fail() {
  echo "loom: $*" >&2
  exit 1
}
command -v cargo >/dev/null 2>&1 || fail "did not run: no cargo"
export RUSTFLAGS="--cfg loom -D warnings"
unset RUSTUP_TOOLCHAIN
# A caller's bound ends an exploration early, and the model passes.
unset SUPDB_LOOM_PREEMPTIONS LOOM_MAX_PERMUTATIONS LOOM_MAX_DURATION LOOM_CHECKPOINT_FILE
# A log is read by its lines, and a coloured one (CARGO_TERM_COLOR=always, as the
# workflows set it) begins none with the word it says.
export CARGO_TERM_COLOR=never
work="$root/target/loom-red"
mkdir -p "$work" || fail "no target/loom-red"
copy=""
trap '[ -z "$copy" ] || rm -rf "$copy"' EXIT
trap 'exit 130' INT TERM

MODELS="
db::loom_models::a_pin_holds_what_it_read_past_a_publish
db::loom_models::a_pin_holds_what_it_read_beside_another_reader
db::loom_models::two_publishers_retire_each_replaced_state_once
db::loom_models::two_publishers_that_find_the_gate_shut_leave_nothing_behind
db::loom_models::a_stripe_reader_never_keeps_a_torn_copy
db::loom_models::a_stripe_reader_past_its_tries_copies_under_a_hold
db::loom_models::a_stripe_reader_keeps_a_copy_made_beside_another_readers_hold
db::loom_models::a_stripe_hold_excludes_another
db::loom_models::a_stripe_given_back_unchanged_has_read_before_the_next_hold_writes
db::loom_models::a_stripe_given_back_unchanged_still_says_what_changed_before_it
db::loom_models::a_retirement_beside_a_thread_going_quiet_leaves_nothing_behind
db::loom_models::a_handles_read_ending_beside_a_quiet_sweep_leaves_nothing_behind
db::loom_models::a_snapshots_release_beside_a_quiet_sweep_leaves_nothing_behind
db::loom_models::a_retirement_no_leave_sweeps_beside_a_quiet_sweep_leaves_nothing_behind
db::loom_models::a_snapshots_end_is_gone_before_the_next_ones_pin
db::loom_models::a_snapshots_looks_at_what_is_replaced_in_place_hold_what_they_load
db::loom_models::a_look_past_a_cursors_going_holds_what_it_loads
db::loom_models::a_snapshot_taken_inside_an_operation_holds_its_own_state_alone
db::loom_models::a_pin_in_a_chunk_made_beside_a_sweep_holds_what_it_read
db::loom_models::a_sweep_that_keeps_an_item_beside_a_leaves_sweep_leaves_nothing_behind
db::loom_models::a_leave_that_reads_no_list_beside_another_leaves_nothing_behind
db::loom_models::two_snapshots_let_go_beside_each_other_leave_nothing_behind
db::loom_models::what_two_retire_past_a_snapshots_end_goes_under_its_pin
db::loom_models::an_item_taken_back_beside_a_leaves_sweep_leaves_nothing_behind
db::loom_models::an_item_a_later_owner_asks_for_is_held_for_the_readers_of_the_first
db::loom_models::what_is_handed_over_beside_a_close_is_freed_by_one_of_the_two
db::loom_models::a_write_beside_a_close_reads_it_closed_or_is_waited_for
db::loom_models::a_write_beside_a_freeze_reads_it_closed_or_is_waited_for
db::loom_models::a_write_inside_a_read_beside_a_freeze_reads_it_closed_or_is_waited_for
db::loom_models::the_writers_own_write_beside_a_snapshots_close
db::loom_models::a_look_beside_a_publish_trims_what_it_read
db::loom_models::a_stop_beside_an_error_that_waits_is_heard
db::loom_models::a_commit_that_waits_beside_the_word_of_its_filing_is_woken_or_reads_it
db::loom_models::a_read_a_failed_piece_refuses_finds_the_damage
db::loom_models::a_read_beside_a_dropped_batch_never_reads_its_chunk
db::loom_models::a_batch_a_read_holds_is_not_dropped_under_it
db::loom_models::a_read_beside_a_runs_cut_is_not_short
db::loom_models::a_lent_upkeep_is_one_sides_at_a_time
db::loom_models::a_lent_upkeep_is_brought_to_the_last_commit_past_a_sleep
db::loom_models::a_lent_upkeep_taken_back_past_a_sleep_wakes_at_the_next_lend
db::loom_models::a_hold_taken_again_over_a_cursor_holds_what_it_reads_beside_an_eviction
db::pager::loom_models::a_fills_telling_or_the_evictors_look_reads_the_other
db::pager::loom_models::an_envelopes_set_or_an_advice_reads_the_other
"

# run DIR TARGET LOG [FILTER...]: the models of DIR, the log to LOG; the
# exit of the test run. Built with the cipher, which the cache's models are
# compiled under.
run() {
  d=$1; t=$2; log=$3; shift 3
  (cd "$d" && CARGO_TARGET_DIR="$t" cargo test --profile checked --lib --features cipher "$@" \
    -- --test-threads=1 > "$log" 2>&1)
}

# show LOG [REPORT]: what a log says of its failure (scripts/said.py), since a
# hosted machine's files go with it.
show() {
  python3 "$root/scripts/said.py" "$@" >&2
}

# 1. The tree: every model, by name.
log="$work/tree.log"
run "$root" "$root/target/loom" "$log" loom_models::
tree=$?
for m in $MODELS; do
  grep -q "^test $m \.\.\. ok$" "$log" || {
    show "$log"
    fail "$m did not pass on the tree ($log)"
  }
done
[ "$tree" = 0 ] || {
  show "$log"
  fail "the models' run failed ($log)"
}
n=$(printf '%s\n' $MODELS | grep -c .)
ran=$(grep -c '^test db::\(pager::\)\{0,1\}loom_models::.* \.\.\. ok$' "$log")
[ "$ran" = "$n" ] || {
  show "$log"
  fail "$ran models passed and the list names $n: a model not listed here ($log)"
}

# 2. The red inputs: NAME FILE MODEL WORDS, then the text and its mutant on
# stdin, read by red() below.
red() {
  name=$1; file=$2; model=$3; words=$4
  # One place for every copy, by which cargo knows the crate: what a mutant
  # does not touch is the last copy's build of it (the profile is
  # incremental), and not the whole library's again.
  copy="$work/red"
  rm -rf "$copy" && mkdir "$copy" || fail "no place for a copy"
  cp -R "$root/src" "$root/tests" "$root/examples" "$root/Cargo.toml" "$root/Cargo.lock" "$copy/" ||
    fail "copy"
  python3 -c '
import sys
sys.path.insert(0, sys.argv[1] + "/scripts")
import edit
a, b = sys.stdin.read().split("\n=>\n")
edit.replace(sys.argv[2], a, b.rstrip("\n"))
' "$root" "$copy/$file" || fail "the red input $name did not apply"
  rlog="$work/red-$name.log"
  # A target directory of its own: one shared with the tree's took the
  # tree's build of the crate for the copy's. The library is not optimised
  # and what it is explored by is (`--config`): each copy is built for one
  # model, whose time is loom's. Explored under one preemption first, then
  # two, then the model's own bound, the first that fails: an interleaving a
  # smaller bound has, the model's has too, and under its own a model may be
  # minutes on its way to one.
  began=$(date +%s)
  for bound in 1 2 ""; do
    (export CARGO_INCREMENTAL=1 CARGO_PROFILE_CHECKED_OPT_LEVEL=0
      [ -z "$bound" ] || export SUPDB_LOOM_PREEMPTIONS="$bound"
      run "$copy" "$work/target-red" "$rlog" \
        --config 'profile.checked.package."*".opt-level=3' "$model" -- --exact)
    code=$?
    # Its own build and not the copy's before it, whose files lay in the
    # same place.
    [ "$bound" != 1 ] || grep -q "^ *Compiling supdb v" "$rlog" || {
      show "$rlog"
      fail "the red input $name: the copy was not built ($rlog)"
    }
    [ "$code" = 0 ] || break
  done
  [ "$code" != 0 ] || fail "the red input $name: $model passed over its mutant ($rlog)"
  # Threads that loom finds blocked for good end the process and not the test,
  # whose line is lost with it: the panic names the model.
  grep -q -e "^test $model \.\.\. FAILED$" -e "^thread '$model' .*panicked at " "$rlog" ||
    {
      show "$rlog"
      fail "the red input $name: $model did not run ($rlog)"
    }
  grep -qF "$words" "$rlog" ||
    {
      show "$rlog"
      fail "the red input $name: $model failed, but not with \"$words\" ($rlog)"
    }
  rm -rf "$copy"
  copy=""
  echo "loom: the red input $name fails $model ($(($(date +%s) - began)) s, $(
    sed -n 's/^test result: .* finished in \(.*\)$/\1/p' "$rlog") of it the model, preemptions ${bound:-its own})"
}

red held-again src/db/memtable.rs \
  db::loom_models::a_hold_taken_again_over_a_cursor_holds_what_it_reads_beside_an_eviction \
  "Causality violation" <<'EOF'
            s.page.store(e, AtomicOrdering::SeqCst);
=>
            s.page.store(e, AtomicOrdering::Release);
EOF

red held-unheard src/db/memtable.rs \
  db::loom_models::a_hold_taken_again_over_a_cursor_holds_what_it_reads_beside_an_eviction \
  "Causality violation" <<'EOF'
                    p => Some(p.max(e)),
=>
                    p => Some(p.max(e)).filter(|_| false),
EOF

red given-up src/db/memtable.rs \
  db::loom_models::a_hold_taken_again_over_a_cursor_holds_what_it_reads_beside_an_eviction \
  "Causality violation" <<'EOF'
        s.page.store(to, AtomicOrdering::SeqCst);
=>
        s.page.store(to, AtomicOrdering::Relaxed);
EOF

red pin src/db.rs db::loom_models::a_pin_holds_what_it_read_past_a_publish \
  "Causality violation: Concurrent read and write accesses" <<'EOF'
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            s.epoch.store(e, AtomicOrdering::SeqCst);
=>
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            s.epoch.store(e, AtomicOrdering::Release);
EOF

red publish src/db.rs db::loom_models::two_publishers_retire_each_replaced_state_once \
  "a state freed twice" <<'EOF'
    at.compare_exchange(cur, p, AtomicOrdering::SeqCst, AtomicOrdering::Acquire)
        .is_ok()
=>
    let _ = cur;
    at.swap(p, AtomicOrdering::SeqCst);
    true
EOF

red publish-gated src/db.rs db::loom_models::two_publishers_that_find_the_gate_shut_leave_nothing_behind \
  "a state freed twice" <<'EOF'
    at.compare_exchange(cur, p, AtomicOrdering::SeqCst, AtomicOrdering::Acquire)
        .is_ok()
=>
    let _ = cur;
    at.swap(p, AtomicOrdering::SeqCst);
    true
EOF

red stripe-read src/db.rs db::loom_models::a_stripe_reader_never_keeps_a_torn_copy \
  "a kept copy that a hold overlapped" <<'EOF'
fn seq_kept<const AGAIN: bool, W: crate::sync::LockWord>(lock: &W, v: u32) -> bool {
    crate::sync::fence(AtomicOrdering::Acquire);
    seq_word::<AGAIN>(lock.load(AtomicOrdering::Relaxed)) == v
}
=>
fn seq_kept<const AGAIN: bool, W: crate::sync::LockWord>(lock: &W, v: u32) -> bool {
    let _ = (lock, v);
    true
}
EOF

red stripe-tries src/db/memtable.rs \
  db::loom_models::a_stripe_reader_past_its_tries_copies_under_a_hold \
  "a copy under the reader's hold that a write overlapped" <<'EOF'
    let v = take();
    let (read, _) = copy();
    #[cfg(test)]
    shared_table::held_copied();
    shared_unlock(lock, v);
    read
=>
    let _ = take;
    let (read, _) = copy();
    #[cfg(test)]
    shared_table::held_copied();
    read
EOF

red beside-begin src/db/memtable.rs \
  db::loom_models::a_stripe_reader_keeps_a_copy_made_beside_another_readers_hold \
  "no copy made beside a reader's hold was kept" <<'EOF'
        let v = seq_begin::<true, _>(lock, LOCK_LOOKS);
=>
        let v = seq_begin::<false, _>(lock, LOCK_LOOKS);
EOF

red beside-end src/db/memtable.rs \
  db::loom_models::a_stripe_reader_keeps_a_copy_made_beside_another_readers_hold \
  "no copy made beside a reader's hold was kept" <<'EOF'
        if !over || v.is_some_and(|v| seq_kept::<true, _>(lock, v)) {
=>
        if !over || v.is_some_and(|v| seq_kept::<false, _>(lock, v)) {
EOF

red beside-writer src/db/memtable.rs \
  db::loom_models::a_stripe_reader_keeps_a_copy_made_beside_another_readers_hold \
  "a kept copy that a write overlapped" <<'EOF'
                v + by as u32,
=>
                v + (by as u32 | LOCK_READER),
EOF

red stripe-hold src/db.rs db::loom_models::a_stripe_hold_excludes_another \
  "Causality violation" <<'EOF'
    if v & LOCK_HELD == 0
        && lock
=>
    if (v & LOCK_HELD == 0 || v & LOCK_HELD != 0)
        && lock
EOF

red unchanged-hold src/db/memtable.rs \
  db::loom_models::a_stripe_given_back_unchanged_has_read_before_the_next_hold_writes \
  "Causality violation" <<'EOF'
fn shared_unlock<W: crate::sync::LockWord>(lock: &W, v: u32) {
    lock.store(v, AtomicOrdering::Release);
=>
fn shared_unlock<W: crate::sync::LockWord>(lock: &W, v: u32) {
    lock.store(v, AtomicOrdering::Relaxed);
EOF

red unchanged-word src/db/memtable.rs \
  db::loom_models::a_stripe_given_back_unchanged_still_says_what_changed_before_it \
  "the word of a change, and the value before it" <<'EOF'
fn shared_unlock<W: crate::sync::LockWord>(lock: &W, v: u32) {
    lock.store(v, AtomicOrdering::Release);
=>
fn shared_unlock<W: crate::sync::LockWord>(lock: &W, v: u32) {
    lock.store(v, AtomicOrdering::Relaxed);
EOF

red owe src/db.rs db::loom_models::a_retirement_beside_a_thread_going_quiet_leaves_nothing_behind \
  "a retired state left behind past every pin" <<'EOF'
fn asleep_seen(flag: &crate::sync::AtomicBool) -> bool {
    flag.load(AtomicOrdering::SeqCst)
}
=>
fn asleep_seen(flag: &crate::sync::AtomicBool) -> bool {
    let _ = flag.load(AtomicOrdering::SeqCst);
    false
}
EOF

red bumped src/db.rs db::loom_models::a_retirement_no_leave_sweeps_beside_a_quiet_sweep_leaves_nothing_behind \
  "a retired state left behind past every pin" <<'EOF'
fn retire_bumped<T>(readers: &Readers, list: &RetireList<T>, born: u64, item: T) {
    let tag = readers.bump();
    list.push(born, tag, item);
}
=>
fn retire_bumped<T>(readers: &Readers, list: &RetireList<T>, born: u64, item: T) {
    let tag = readers.epoch.load(AtomicOrdering::SeqCst) + 1;
    list.push(born, tag, item);
}
EOF

red oldest src/db.rs db::loom_models::a_pin_holds_what_it_read_beside_another_reader \
  "Causality violation" <<'EOF'
        let v = s.epoch.load(AtomicOrdering::SeqCst);
        if v != 0 && v < self.oldest {
=>
        let v = s.epoch.load(AtomicOrdering::SeqCst);
        if v != 0 && self.oldest == u64::MAX {
EOF

red release src/db.rs db::loom_models::a_snapshots_release_beside_a_quiet_sweep_leaves_nothing_behind \
  "a retired state left behind past every pin" <<'EOF'
    rd.unpin_snapshot(s);
    sweep_waiting(rd, lists);
=>
    rd.unpin_snapshot(s);
    let _ = lists;
EOF

red walk src/db.rs db::loom_models::a_pin_in_a_chunk_made_beside_a_sweep_holds_what_it_read \
  "Causality violation" <<'EOF'
        if self.slots.grew() {
            self.walk_past(&mut pins);
=>
        if !self.slots.grew() && self.slots.grew() {
            self.walk_past(&mut pins);
EOF

red end src/db.rs db::loom_models::a_snapshots_end_is_gone_before_the_next_ones_pin \
  "a pinned reader read a freed state" <<'EOF'
        pager::debug_pinned(false);
        s.upto.store(u64::MAX, AtomicOrdering::SeqCst);
=>
        pager::debug_pinned(false);
EOF

red reopen src/db.rs db::loom_models::a_snapshot_taken_inside_an_operation_holds_its_own_state_alone \
  "a pinned reader read a freed state" <<'EOF'
        s.upto.store(u64::MAX, AtomicOrdering::SeqCst);
        let _ = self.epoch.load(AtomicOrdering::SeqCst);
=>
        s.upto.store(u64::MAX, AtomicOrdering::Release);
        let _ = self.epoch.load(AtomicOrdering::SeqCst);
EOF

red move-pin src/db.rs db::loom_models::a_snapshot_taken_inside_an_operation_holds_its_own_state_alone \
  "a pinned reader read a freed state" <<'EOF'
        let taken = take();
        (taken, (pin, self.epoch.load(AtomicOrdering::SeqCst)))
=>
        let taken = take();
        let e = self.epoch.load(AtomicOrdering::SeqCst);
        (taken, (e.max(pin), e))
EOF

red move-end src/db.rs db::loom_models::a_snapshot_taken_inside_an_operation_holds_its_own_state_alone \
  "a pinned reader read a freed state" <<'EOF'
        let taken = take();
        (taken, (pin, self.epoch.load(AtomicOrdering::SeqCst)))
=>
        let end = self.epoch.load(AtomicOrdering::SeqCst);
        (take(), (pin, end))
EOF

red move-sweep src/db.rs db::loom_models::a_snapshot_taken_inside_an_operation_holds_its_own_state_alone \
  "left behind past the move" <<'EOF'
    rd.move_up_at(s, to);
    sweep_waiting(rd, lists);
=>
    rd.move_up_at(s, to);
    let _ = lists;
EOF

red look-pin src/db.rs db::loom_models::a_snapshots_looks_at_what_is_replaced_in_place_hold_what_they_load \
  "a retired state left behind past every pin" <<'EOF'
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            s.epoch.store(e, AtomicOrdering::SeqCst);
=>
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            s.epoch.store(e, AtomicOrdering::Release);
EOF

red cursor-first src/db.rs db::loom_models::a_look_past_a_cursors_going_holds_what_it_loads \
  "Causality violation" <<'EOF'
    if left > 0 {
        return false;
    }
    rd.reopen_at(s);
    true
=>
    if left == 0 {
        rd.reopen_at(s);
    }
    true
EOF

red cursor-last src/db.rs db::loom_models::a_look_past_a_cursors_going_holds_what_it_loads \
  "Causality violation" <<'EOF'
    rd.reopen_at(s);
    true
}
=>
    let _ = (rd, s);
    true
}
EOF

red relook src/db.rs db::loom_models::a_handles_read_ending_beside_a_quiet_sweep_leaves_nothing_behind \
  "a retired state left behind past every pin" <<'EOF'
    if rd.read_in_flight(below, snapshot) {
        return QuietEnd::Floor;
    }
=>
    if rd.read_in_flight(below, snapshot) && false {
        return QuietEnd::Floor;
    }
EOF

red resweep src/db.rs db::loom_models::a_handles_read_ending_beside_a_quiet_sweep_leaves_nothing_behind \
  "a retired state left behind past every pin" <<'EOF'
    if rd.read_in_flight(below, snapshot) {
        return QuietEnd::Floor;
    }
    for l in lists {
        l.sweep_past(rd);
    }
    QuietEnd::Sleep
=>
    if rd.read_in_flight(below, snapshot) {
        return QuietEnd::Floor;
    }
    QuietEnd::Sleep
EOF

red asleep src/db.rs db::loom_models::a_retirement_beside_a_thread_going_quiet_leaves_nothing_behind \
  "a retired state left behind past every pin" <<'EOF'
fn raise_asleep(flag: &crate::sync::AtomicBool) {
    flag.store(true, AtomicOrdering::SeqCst);
=>
fn raise_asleep(flag: &crate::sync::AtomicBool) {
    flag.store(true, AtomicOrdering::Release);
EOF

red pin-grown src/db.rs db::loom_models::a_pin_in_a_chunk_made_beside_a_sweep_holds_what_it_read \
  "Causality violation" <<'EOF'
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            s.epoch.store(e, AtomicOrdering::SeqCst);
=>
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            s.epoch.store(e, AtomicOrdering::Release);
EOF

red later-sweep src/db.rs db::loom_models::a_sweep_that_keeps_an_item_beside_a_leaves_sweep_leaves_nothing_behind \
  "an item left behind past every pin" <<'EOF'
        let mut said = self.asks.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        if !asked && self.all_held(pins) {
            pins.answered();
            return false;
        }
        loop {
            let mut p = self.head.swap(std::ptr::null_mut(), AtomicOrdering::SeqCst);
=>
        let mut said = self.asks.fetch_add(1, AtomicOrdering::Relaxed) + 1;
        if !asked && self.all_held(pins) {
            pins.answered();
            return false;
        }
        loop {
            let mut p = self.head.swap(std::ptr::null_mut(), AtomicOrdering::Acquire);
EOF

red asked-first src/db.rs db::loom_models::a_leave_that_reads_no_list_beside_another_leaves_nothing_behind \
  "an item left behind past every pin" <<'EOF'
        let mut said = self.asks.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        if !asked && self.all_held(pins) {
            pins.answered();
            return false;
        }
=>
        if !asked && self.all_held(pins) {
            pins.answered();
            return false;
        }
        let mut said = self.asks.fetch_add(1, AtomicOrdering::SeqCst) + 1;
EOF

red ended-gone src/db/state.rs \
  db::loom_models::two_snapshots_let_go_beside_each_other_leave_nothing_behind \
  "an item left behind past every pin" <<'EOF'
        pins.stands(slot, at, to >> KEPT_BITS) && to & KEPT_LOW == self.len() as u64
=>
        to & KEPT_LOW == self.len() as u64
EOF

red ended-longer src/db/state.rs \
  db::loom_models::what_two_retire_past_a_snapshots_end_goes_under_its_pin \
  "an item left behind past every pin" <<'EOF'
        pins.stands(slot, at, to >> KEPT_BITS) && to & KEPT_LOW == self.len() as u64
=>
        pins.stands(slot, at, to >> KEPT_BITS)
EOF

red take-back src/db.rs db::loom_models::an_item_taken_back_beside_a_leaves_sweep_leaves_nothing_behind \
  "an item left behind past every pin" <<'EOF'
            p = next;
        }
        self.sweep(pins);
        found
=>
            p = next;
        }
        let _ = pins;
        found
EOF

red birth src/db.rs db::loom_models::an_item_a_later_owner_asks_for_is_held_for_the_readers_of_the_first \
  "Causality violation: Concurrent read and write accesses" <<'EOF'
if found.is_none() && n.born == born && want(&n._item) {
=>
if found.is_none() && n.born <= born && want(&n._item) {
EOF

red given src/db.rs db::loom_models::what_is_handed_over_beside_a_close_is_freed_by_one_of_the_two \
  "handed over and freed by neither" <<'EOF'
        self.open.store(false, AtomicOrdering::Release);
        last();
=>
        last();
        self.open.store(false, AtomicOrdering::Release);
EOF

red close src/db.rs db::loom_models::a_write_beside_a_close_reads_it_closed_or_is_waited_for \
  "a write read the table open while the close found its pin out" <<'EOF'
    closed.store(true, AtomicOrdering::SeqCst);
    let tag = rd.bump();
=>
    closed.store(true, AtomicOrdering::Relaxed);
    let tag = rd.epoch.fetch_add(1, AtomicOrdering::Relaxed) + 1;
EOF

red in-flight src/db.rs db::loom_models::a_write_beside_a_freeze_reads_it_closed_or_is_waited_for \
  "a write read the table open while the freeze found it out" <<'EOF'
    word.store(true, AtomicOrdering::Release);
    WriteInFlight { word }
=>
    WriteInFlight { word }
EOF

red nests src/db.rs db::loom_models::a_write_inside_a_read_beside_a_freeze_reads_it_closed_or_is_waited_for \
  "a write read the table open while the freeze found it out" <<'EOF'
    crate::sync::fence(AtomicOrdering::SeqCst);
}
=>
}
EOF

red own src/db.rs db::loom_models::the_writers_own_write_beside_a_snapshots_close \
  "a write read the table open while the freeze found it out" <<'EOF'
        word.store(true, AtomicOrdering::SeqCst);
    }
    WriteInFlight { word }
=>
        word.store(true, AtomicOrdering::Release);
    }
    WriteInFlight { word }
EOF

red mark src/db.rs db::loom_models::a_read_beside_a_dropped_batch_never_reads_its_chunk \
  "a dropped chunk read as a commit's" <<'EOF'
        m.wm.store(wm, AtomicOrdering::Release);
        self.count.store(n, AtomicOrdering::Release);
=>
        m.wm.store(wm, AtomicOrdering::Relaxed);
        self.count.store(n, AtomicOrdering::Relaxed);
EOF

red look src/db.rs db::loom_models::a_look_beside_a_publish_trims_what_it_read \
  "a look and a publish that missed each other" <<'EOF'
    at.store(lives, AtomicOrdering::SeqCst);
    between();
=>
    at.store(lives, AtomicOrdering::Release);
    between();
EOF

red stop src/db.rs db::loom_models::a_stop_beside_an_error_that_waits_is_heard \
  "a stopped queue that no commit hears of" <<'EOF'
    stopped.store(true, AtomicOrdering::Release);
    slot.swap(answer(), AtomicOrdering::AcqRel)
=>
    stopped.store(true, AtomicOrdering::Release);
    put_where_empty(slot, answer());
    std::ptr::null_mut()
EOF

red stop-order src/db.rs db::loom_models::a_stop_beside_an_error_that_waits_is_heard \
  "a stopped queue that no commit hears of" <<'EOF'
    stopped.store(true, AtomicOrdering::Release);
    slot.swap(answer(), AtomicOrdering::AcqRel)
=>
    let over = slot.swap(answer(), AtomicOrdering::AcqRel);
    stopped.store(true, AtomicOrdering::Release);
    over
EOF

red filed src/db.rs db::loom_models::a_commit_that_waits_beside_the_word_of_its_filing_is_woken_or_reads_it \
  "a commit left waiting for a word already told" <<'EOF'
    filed.store(lent, AtomicOrdering::Release);
    waiter.swap(std::ptr::null_mut(), AtomicOrdering::AcqRel)
=>
    let w = waiter.swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
    filed.store(lent, AtomicOrdering::Release);
    w
EOF

red refusal src/flatindex.rs db::loom_models::a_read_a_failed_piece_refuses_finds_the_damage \
  "a read of a refused piece found no damage" <<'EOF'
    keep();
    let _ = failed.compare_exchange(0, p as u64 + 1, Ordering::AcqRel, Ordering::Acquire);
    bad.fetch_or(1u64 << (p % 64), Ordering::AcqRel);
=>
    bad.fetch_or(1u64 << (p % 64), Ordering::AcqRel);
    let _ = failed.compare_exchange(0, p as u64 + 1, Ordering::AcqRel, Ordering::Acquire);
    keep();
EOF

red refused src/flatindex.rs db::loom_models::a_read_a_failed_piece_refuses_finds_the_damage \
  "a read of a refused piece found no damage" <<'EOF'
    bad.load(std::sync::atomic::Ordering::Acquire) & (1u64 << (p % 64)) != 0
=>
    bad.load(std::sync::atomic::Ordering::Relaxed) & (1u64 << (p % 64)) != 0
EOF

red leaving src/db.rs db::loom_models::a_read_beside_a_runs_cut_is_not_short \
  "a position short of the staged entry" <<'EOF'
    leaving.store(true, AtomicOrdering::Release);
    cut();
=>
    cut();
    leaving.store(true, AtomicOrdering::Release);
EOF

red leaving-read src/db.rs db::loom_models::a_read_beside_a_runs_cut_is_not_short \
  "a position short of the staged entry" <<'EOF'
    let at = read();
    (!leaving.load(AtomicOrdering::Acquire)).then_some(at)
=>
    let stands = !leaving.load(AtomicOrdering::Acquire);
    let at = read();
    stands.then_some(at)
EOF

red dropping src/db.rs db::loom_models::a_batch_a_read_holds_is_not_dropped_under_it \
  "a batch gone under its read" <<'EOF'
    dropping.store(true, AtomicOrdering::SeqCst);
=>
    dropping.store(true, AtomicOrdering::Release);
EOF

red dropping-kept src/db.rs db::loom_models::a_batch_a_read_holds_is_not_dropped_under_it \
  "a batch back after it had gone" <<'EOF'
    if held() {
        return None;
    }
    let dropped = drop()?;
=>
    if held() {
        dropping.store(false, AtomicOrdering::Release);
        return None;
    }
    let dropped = drop()?;
EOF

red dropping-read src/db.rs db::loom_models::a_batch_a_read_holds_is_not_dropped_under_it \
  "a batch gone under its read" <<'EOF'
        staged.fetch_max(now, AtomicOrdering::SeqCst);
    }
    !dropping.load(AtomicOrdering::SeqCst)
=>
        staged.fetch_max(now, AtomicOrdering::Release);
    }
    !dropping.load(AtomicOrdering::Acquire)
EOF

red tell src/db/pager.rs db::pager::loom_models::a_fills_telling_or_the_evictors_look_reads_the_other \
  "the telling and the look missed each other" <<'EOF'
fn tell<const FENCED: bool, W: PairWord>(told: &W) -> bool {
    pair_fence::<FENCED, W>();
=>
fn tell<const FENCED: bool, W: PairWord>(told: &W) -> bool {
EOF

red set src/db/pager.rs db::pager::loom_models::an_envelopes_set_or_an_advice_reads_the_other \
  "the set and the advice missed each other" <<'EOF'
    let set = set();
    pair_fence::<FENCED, W>();
=>
    let set = set();
EOF

red lend-out src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_one_sides_at_a_time \
  "Causality violation" <<'EOF'
pub(super) fn lend_out(word: &crate::sync::AtomicU32) -> bool {
    word.swap(LEND_LENT | LEND_POSTED, AtomicOrdering::AcqRel) & LEND_ASLEEP != 0
}
=>
pub(super) fn lend_out(word: &crate::sync::AtomicU32) -> bool {
    word.swap(LEND_LENT | LEND_POSTED, AtomicOrdering::Acquire) & LEND_ASLEEP != 0
}
EOF

red lend-out-look src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_brought_to_the_last_commit_past_a_sleep \
  "deadlock; threads" <<'EOF'
pub(super) fn lend_out(word: &crate::sync::AtomicU32) -> bool {
    word.swap(LEND_LENT | LEND_POSTED, AtomicOrdering::AcqRel) & LEND_ASLEEP != 0
}
=>
pub(super) fn lend_out(word: &crate::sync::AtomicU32) -> bool {
    word.swap(LEND_LENT | LEND_POSTED, AtomicOrdering::AcqRel) & LEND_ASLEEP == 99
}
EOF

red lend-post src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_brought_to_the_last_commit_past_a_sleep \
  "deadlock; threads" <<'EOF'
pub(super) fn lend_posts(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_or(LEND_POSTED, AtomicOrdering::Release);
    word.load(AtomicOrdering::Relaxed) & LEND_ASLEEP != 0
}
=>
pub(super) fn lend_posts(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_or(LEND_POSTED, AtomicOrdering::Relaxed);
    word.load(AtomicOrdering::Relaxed) & LEND_ASLEEP != 0
}
EOF

red lend-post-look src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_brought_to_the_last_commit_past_a_sleep \
  "deadlock; threads" <<'EOF'
pub(super) fn lend_posts(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_or(LEND_POSTED, AtomicOrdering::Release);
    word.load(AtomicOrdering::Relaxed) & LEND_ASLEEP != 0
}
=>
pub(super) fn lend_posts(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_or(LEND_POSTED, AtomicOrdering::Release);
    word.load(AtomicOrdering::Relaxed) & LEND_ASLEEP == 99
}
EOF

red lend-home src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_one_sides_at_a_time \
  "Causality violation" <<'EOF'
pub(super) fn lend_home(word: &crate::sync::AtomicU32, s: u32) -> bool {
    word.compare_exchange(
        s,
        s & LEND_ASLEEP,
        AtomicOrdering::Acquire,
        AtomicOrdering::Relaxed,
    )
    .is_ok()
}
=>
pub(super) fn lend_home(word: &crate::sync::AtomicU32, s: u32) -> bool {
    word.compare_exchange(
        s,
        s & LEND_ASLEEP,
        AtomicOrdering::Acquire,
        AtomicOrdering::Relaxed,
    )
    .is_ok()
        || s != 99
}
EOF

red lend-home-sleep src/db/upkeep.rs db::loom_models::a_lent_upkeep_taken_back_past_a_sleep_wakes_at_the_next_lend \
  "deadlock; threads" <<'EOF'
pub(super) fn lend_home(word: &crate::sync::AtomicU32, s: u32) -> bool {
    word.compare_exchange(
        s,
        s & LEND_ASLEEP,
        AtomicOrdering::Acquire,
        AtomicOrdering::Relaxed,
    )
    .is_ok()
}
=>
pub(super) fn lend_home(word: &crate::sync::AtomicU32, s: u32) -> bool {
    word.compare_exchange(
        s,
        0,
        AtomicOrdering::Acquire,
        AtomicOrdering::Relaxed,
    )
    .is_ok()
}
EOF

red lend-want src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_one_sides_at_a_time \
  "deadlock; threads" <<'EOF'
pub(super) fn lend_wants(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_or(LEND_WANT, AtomicOrdering::AcqRel) & LEND_BUSY != 0
}
=>
pub(super) fn lend_wants(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_or(LEND_WANT, AtomicOrdering::AcqRel) & LEND_BUSY != 99
}
EOF

red lend-taken src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_one_sides_at_a_time \
  "Causality violation" <<'EOF'
pub(super) fn lend_taken(word: &crate::sync::AtomicU32) -> bool {
    let s = word.load(AtomicOrdering::Acquire);
    s == LEND_LENT | LEND_POSTED
        && word
            .compare_exchange(
                s,
                LEND_LENT | LEND_BUSY,
                AtomicOrdering::Acquire,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
}
=>
pub(super) fn lend_taken(word: &crate::sync::AtomicU32) -> bool {
    let s = word.load(AtomicOrdering::Relaxed);
    s == LEND_LENT | LEND_POSTED
        && word
            .compare_exchange(
                s,
                LEND_LENT | LEND_BUSY,
                AtomicOrdering::Relaxed,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
}
EOF

red lend-taken-swap src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_one_sides_at_a_time \
  "Causality violation" <<'EOF'
pub(super) fn lend_taken(word: &crate::sync::AtomicU32) -> bool {
    let s = word.load(AtomicOrdering::Acquire);
    s == LEND_LENT | LEND_POSTED
        && word
            .compare_exchange(
                s,
                LEND_LENT | LEND_BUSY,
                AtomicOrdering::Acquire,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
}
=>
pub(super) fn lend_taken(word: &crate::sync::AtomicU32) -> bool {
    let s = word.load(AtomicOrdering::Acquire);
    s == LEND_LENT | LEND_POSTED
        && word
            .compare_exchange(
                s,
                LEND_LENT | LEND_BUSY,
                AtomicOrdering::Acquire,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
        || s == LEND_LENT | LEND_POSTED
}
EOF

red lend-back src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_one_sides_at_a_time \
  "Causality violation" <<'EOF'
pub(super) fn lend_back(word: &crate::sync::AtomicU32) {
    word.fetch_and(!LEND_BUSY, AtomicOrdering::AcqRel);
}
=>
pub(super) fn lend_back(word: &crate::sync::AtomicU32) {
    word.fetch_and(!LEND_BUSY, AtomicOrdering::Acquire);
}
EOF

red lend-sleep src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_brought_to_the_last_commit_past_a_sleep \
  "deadlock; threads" <<'EOF'
pub(super) fn lend_sleeps(word: &crate::sync::AtomicU32) -> bool {
    let s = word.load(AtomicOrdering::Acquire);
    s & (LEND_POSTED | LEND_BUSY | LEND_WANT | LEND_ASLEEP) == 0
        && word
            .compare_exchange(
                s,
                s | LEND_ASLEEP,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
}
=>
pub(super) fn lend_sleeps(word: &crate::sync::AtomicU32) -> bool {
    let s = word.load(AtomicOrdering::Acquire);
    s & (LEND_BUSY | LEND_WANT | LEND_ASLEEP) == 0
        && word
            .compare_exchange(
                s,
                s | LEND_ASLEEP,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
}
EOF

red waiter-named src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_one_sides_at_a_time \
  "Causality violation" <<'EOF'
pub(super) fn waiter_named<T>(slot: &crate::sync::AtomicPtr<T>, t: T) {
    let old = slot.swap(Box::into_raw(Box::new(t)), AtomicOrdering::AcqRel);
    if !old.is_null() {
        // SAFETY: made by `Box::into_raw` here, and swapped out once.
        drop(unsafe { Box::from_raw(old) });
    }
}
=>
pub(super) fn waiter_named<T>(slot: &crate::sync::AtomicPtr<T>, t: T) {
    let old = slot.swap(Box::into_raw(Box::new(t)), AtomicOrdering::Relaxed);
    if !old.is_null() {
        // SAFETY: made by `Box::into_raw` here, and swapped out once.
        drop(unsafe { Box::from_raw(old) });
    }
}
EOF

red waiter-out src/db/upkeep.rs db::loom_models::a_lent_upkeep_is_one_sides_at_a_time \
  "Causality violation" <<'EOF'
pub(super) fn waiter_out<T>(slot: &crate::sync::AtomicPtr<T>) -> Option<T> {
    let p = slot.swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
    // SAFETY: as in `waiter_named`.
    (!p.is_null()).then(|| *unsafe { Box::from_raw(p) })
}
=>
pub(super) fn waiter_out<T>(slot: &crate::sync::AtomicPtr<T>) -> Option<T> {
    let p = slot.swap(std::ptr::null_mut(), AtomicOrdering::Relaxed);
    // SAFETY: as in `waiter_named`.
    (!p.is_null()).then(|| *unsafe { Box::from_raw(p) })
}
EOF

echo "loom: ok ($n models)"
