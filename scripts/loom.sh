#!/bin/sh
# The lock-free protocols under the model checker, run by the `loom` group
# of scripts/check.sh: the lib built with `--cfg loom`, under which the
# atomics of the pins, the retire lists, the state pointer's publish and a
# shared table's stripes are loom's (src/sync.rs), and the models of
# src/db/loom_models.rs explored, each required by name to pass.
#
#   sh scripts/loom.sh           # prints `loom: ok (...)`
#
# Then each model's red input: a copy of the tree with the mutant that
# breaks the protocol it holds, in which that model has to fail with the
# words its assertion or loom's check gives. A model that passes over its
# mutant has shown nothing about the tree:
#   the pin           its store a release (`Readers::pin`): a reader whose
#                     pin the sweep reads past reads a state the sweep
#                     frees, a read beside the free that nothing orders
#                     (loom's check of the state's cell);
#   the quiet sweep   the barrier on every thread reaching no thread
#                     (`Readers::quiet_barrier`, `Landing::rendezvous`): a
#                     state a
#                     reader's leave read past as an empty list, while the
#                     publisher's sweep read the reader's pin, is left
#                     behind once both have ended;
#   the wake          a retirement's read of the quiet thread's flag
#                     answering no (`asleep_seen`): a state retired after
#                     the quiet sweep read the list empty, which the
#                     reader's leave read past too, waits for a sweep that
#                     never comes;
#   the look at reads a quiet sweep's look at the pins gone, or its sweep
#                     after the look (`sweep_quiet_lists`): a handle's read,
#                     whose leave sweeps nothing, holds a state past the
#                     sweep and leaves it behind as the thread sleeps;
#   the publish       the compare-and-swap an unconditional swap
#                     (`publish_over`): two publishers both replace the
#                     state one of them read, which is retired twice;
#   a stripe's hold   the reader's second reading of the lock gone
#                     (`seq_kept`), and the writer's test for a hold taken
#                     gone (`shared_lock`): a torn copy kept, two holds at
#                     once.
# Two mutants of the wake's pair survive and are not red inputs: the
# push's count weakened to relaxed (`RetireList::push`) and the
# retirement's read of the flag weakened (`asleep_seen`). The sweep that
# follows every push makes sequentially consistent read-modify-writes,
# each followed by a fence under the mapping below, and the quiet side's
# store of the flag fences, so the pair is fenced whatever those two
# accesses' own orderings; so it is on x86-64 (locked instructions) and
# on ARM (a store-release no later load-acquire passes). The language
# model needs both, and both stay sequentially consistent; the wake taken
# away is the mutant that holds the pair.
# The copies stand under target/loom-red, so cargo reads the configuration
# the tree's builds read, and are removed at the end.
#
# Under loom a `SeqCst` store or read-modify-write is followed by a `SeqCst`
# fence (src/sync.rs says why, and what that can hide). The reader table's
# `asym_pins` arm is not modelled: the table is made with the pins
# fencing. The barrier on every thread a thread going quiet issues
# (`Readers::quiet_barrier`) is modelled as a meeting with each other
# thread between two of its steps (`crate::sync::Landing`): what either
# did before is seen by what the other does after, which is `membarrier`'s
# promise; a model's thread marks the steps a barrier does not land in.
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
work="$root/target/loom-red"
mkdir -p "$work" || fail "no target/loom-red"
copy=""
trap '[ -z "$copy" ] || rm -rf "$copy"' EXIT
trap 'exit 130' INT TERM

MODELS="
db::loom_models::a_pin_holds_what_it_read_past_a_publish
db::loom_models::a_pin_holds_what_it_read_beside_another_reader
db::loom_models::two_publishers_retire_each_replaced_state_once
db::loom_models::a_stripe_reader_never_keeps_a_torn_copy
db::loom_models::a_stripe_hold_excludes_another
db::loom_models::a_retirement_beside_a_thread_going_quiet_leaves_nothing_behind
db::loom_models::a_handles_read_ending_beside_a_quiet_sweep_leaves_nothing_behind
"

# run DIR TARGET LOG [FILTER...]: the models of DIR, the log to LOG; the
# exit of the test run.
run() {
  d=$1; t=$2; log=$3; shift 3
  (cd "$d" && CARGO_TARGET_DIR="$t" cargo test --profile checked --lib "$@" \
    -- --test-threads=1 > "$log" 2>&1)
}

# 1. The tree: every model, by name.
log="$work/tree.log"
run "$root" "$root/target/loom" "$log" db::loom_models::
tree=$?
for m in $MODELS; do
  grep -q "^test $m \.\.\. ok$" "$log" || {
    tail -n 60 "$log" >&2
    fail "$m did not pass on the tree ($log)"
  }
done
[ "$tree" = 0 ] || fail "the models' run failed ($log)"
n=$(printf '%s\n' $MODELS | grep -c .)
ran=$(grep -c '^test db::loom_models::.* \.\.\. ok$' "$log")
[ "$ran" = "$n" ] || fail "$ran models passed and the list names $n: a model not listed here ($log)"

# 2. The red inputs: NAME FILE MODEL WORDS, then the text and its mutant on
# stdin, read by red() below.
red() {
  name=$1; file=$2; model=$3; words=$4
  copy="$(mktemp -d "$work/red.XXXXXX")" || fail "no temporary directory"
  cp -R "$root/src" "$root/tests" "$root/examples" "$root/Cargo.toml" "$root/Cargo.lock" "$copy/" ||
    fail "copy"
  python3 -c '
import sys
p, name = sys.argv[1], sys.argv[2]
a, b = sys.stdin.read().split("\n=>\n")
s = open(p).read()
if s.count(a) != 1:
    sys.exit("loom: the red input %s finds its text %d times" % (name, s.count(a)))
open(p, "w").write(s.replace(a, b.rstrip("\n")))
' "$copy/$file" "$name" || fail "the red input $name did not apply"
  rlog="$work/red-$name.log"
  # A target directory of its own: one shared with the tree's took the
  # tree's build of the crate for the copy's.
  run "$copy" "$work/target-red" "$rlog" "$model" -- --exact
  [ $? != 0 ] || fail "the red input $name: $model passed over its mutant ($rlog)"
  grep -q "^test $model \.\.\. FAILED$" "$rlog" ||
    fail "the red input $name: $model did not run ($rlog)"
  grep -qF "$words" "$rlog" ||
    fail "the red input $name: $model failed, but not with \"$words\" ($rlog)"
  rm -rf "$copy"
  copy=""
  echo "loom: the red input $name fails $model"
}

red pin src/db.rs db::loom_models::a_pin_holds_what_it_read_past_a_publish \
  "Causality violation: Concurrent read and write accesses" <<'EOF'
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            self.slots[slot].epoch.store(e, AtomicOrdering::SeqCst);
=>
        loop {
            let e = self.epoch.load(AtomicOrdering::SeqCst);
            self.slots[slot].epoch.store(e, AtomicOrdering::Release);
EOF

red quiet src/sync.rs db::loom_models::a_pin_holds_what_it_read_past_a_publish \
  "a retired state left behind past every pin" <<'EOF'
            for m in &self.0 {
                drop(m.lock().unwrap());
            }
=>
            let _ = &self.0;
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

red stripe-read src/db.rs db::loom_models::a_stripe_reader_never_keeps_a_torn_copy \
  "a kept copy that a hold overlapped" <<'EOF'
fn seq_kept<W: crate::sync::LockWord>(lock: &W, v: u32) -> bool {
    crate::sync::fence(AtomicOrdering::Acquire);
    lock.load(AtomicOrdering::Relaxed) == v
}
=>
fn seq_kept<W: crate::sync::LockWord>(lock: &W, v: u32) -> bool {
    let _ = (lock, v);
    true
}
EOF

red stripe-hold src/db.rs db::loom_models::a_stripe_hold_excludes_another \
  "Causality violation" <<'EOF'
        if v & 1 == 0
            && lock
=>
        if lock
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

echo "loom: ok ($n models)"
