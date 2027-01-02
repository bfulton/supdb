use super::{
    close_to_writes, fence_and_sweep, own_write_begins, write_is_out, write_reads_closed, Readers,
    RetireList,
};
use crate::litmus;
use crate::sync::AtomicBool;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release, SeqCst},
};
use std::sync::Arc;

/// The rounds of the fenced pairs here, twice the others': their bare copies
/// show the outcome once in some hundred thousand rounds on x86-64.
const ROUNDS: u64 = 2 * litmus::ROUNDS;

struct Round {
    rd: Readers,
    list: RetireList<u64>,
    /// The round both sides start on, and the rounds each has ended.
    go: AtomicU64,
    read_done: AtomicU64,
    retire_done: AtomicU64,
    /// The leave's read of the length, this round.
    saw_len: AtomicU64,
}

/// Which pair a round runs, each side its publish and then its read at
/// the code's own orderings and nothing between: a handle's leave (a
/// release, then a relaxed read) against a retirement's push and its
/// sweep's read of the pins, or a snapshot's release
/// (`Readers::unpin_snapshot`, then `RetireList::len_quiet`), or the sweep a
/// handle makes behind another unpin, by the function the engine makes it with
/// (`fence_and_sweep`), against the push and the quiet sweep's look
/// (`Readers::read_in_flight`).
///
/// Under fenced pins (`Readers::asym`), a read's pin against the quiet
/// sweep's look (`sweep_quiet_lists`): the pin, a plain store, and then
/// what the read reads of the loop (the list's length); the loop's
/// push, the barrier the look issues (`Readers::sync_pins`), and its
/// read of the pins. `AsymBare` is the same without the barrier.
#[derive(Clone, Copy, PartialEq)]
enum Pair {
    Leave,
    Release,
    Behind,
    Asym,
    AsymBare,
}

/// `at` waited for until it reads `v`.
fn wait(at: &AtomicU64, v: u64) {
    litmus::until(|| at.load(Acquire) == v);
}

/// A spin of `n` turns: each side's start within a round is moved by
/// a few of these, so that the two sides' accesses meet.
fn delay(n: u64) {
    for k in 0..n {
        std::hint::black_box(k);
    }
}

/// A round's delay for a side: 0 to 15 turns, from the round and the
/// side by a multiplicative hash.
fn jitter(i: u64, side: u64) -> u64 {
    (i.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ side.wrapping_mul(0xc2b2_ae3d_27d4_eb4f)) >> 60
}

/// The rounds of `n` whose leave read the list empty while the
/// retirement read the pin.
fn rounds(n: u64, pair: Pair) -> u64 {
    let asym = matches!(pair, Pair::Asym | Pair::AsymBare);
    let w = Arc::new(Round {
        rd: Readers::new(asym),
        list: RetireList::new(),
        go: AtomicU64::new(0),
        read_done: AtomicU64::new(0),
        retire_done: AtomicU64::new(0),
        saw_len: AtomicU64::new(0),
    });
    assert_eq!(w.rd.asym, asym, "premise: the pins fenced as the pair asks");
    let slot = w.rd.claim().expect("a slot");
    let r = w.clone();
    let reader = std::thread::spawn(move || {
        for i in 1..=n {
            if asym {
                // The read's pin is the round's race: taken after the
                // start, then the read of what the loop wrote.
                r.read_done.store(i, Release);
                wait(&r.go, i);
                delay(jitter(i, 1));
                r.rd.pin(slot);
                let len = r.list.len_quiet();
                r.saw_len.store(len as u64, Relaxed);
                r.read_done.store(i + n, Release);
                wait(&r.retire_done, i);
                continue;
            }
            r.rd.pin(slot);
            r.read_done.store(i, Release);
            wait(&r.go, i);
            delay(jitter(i, 1));
            let len = match pair {
                // The leave: the unpin, and the gate after it.
                Pair::Leave => {
                    r.rd.unpin(slot);
                    r.list.len()
                }
                // The unpin, and the handle's own sweep: how many were
                // taken out of the list is read on the other side, where
                // the round's item is left.
                Pair::Behind => {
                    r.rd.unpin(slot);
                    fence_and_sweep(&r.rd, &[&r.list]);
                    0
                }
                // The release (`release_and_sweep`): the unpin, and the
                // lengths read.
                _ => {
                    r.rd.unpin_snapshot(&r.rd.slots[slot]);
                    r.list.len_quiet()
                }
            };
            r.saw_len.store(len as u64, Relaxed);
            r.read_done.store(i + n, Release);
            wait(&r.retire_done, i);
        }
    });
    let t = w.clone();
    let retirer = std::thread::spawn(move || {
        let mut missed = 0;
        for i in 1..=n {
            // The item made before the round, so that the push is its
            // count and its link alone.
            let item = Box::new(i);
            wait(&t.go, i);
            delay(jitter(i, 2));
            // The retirement: the push, then the read of the pins, the
            // sweep's or the quiet sweep's look's.
            t.list.push(0, i, *item);
            if pair == Pair::Asym {
                t.rd.sync_pins();
            }
            let pinned = if pair == Pair::Leave {
                t.rd.walk_pins(0) != u64::MAX
            } else {
                t.rd.read_in_flight(u64::MAX, |_| false)
            };
            wait(&t.read_done, i + n);
            let missed_here = if asym {
                // The look read no pin while the read read the list
                // empty: the loop sleeps on what the read holds.
                !pinned && t.saw_len.load(Relaxed) == 0
            } else if pair == Pair::Behind {
                // The look left the item to the handle's sweep, which left
                // it too.
                pinned && t.list.len() > 0
            } else {
                pinned && t.saw_len.load(Relaxed) == 0
            };
            if missed_here {
                missed += 1;
            }
            if asym {
                // The other thread's pin, given up on this one: counted here
                // first, since a debug build counts each thread's own.
                super::pager::debug_pinned(true);
                t.rd.unpin_at(&t.rd.slots[slot]);
            }
            // Nothing pinned now: the round's item freed before the next.
            t.list.sweep(&t.rd);
            assert_eq!(t.list.len(), 0);
            t.retire_done.store(i, Release);
        }
        missed
    });
    for i in 1..=n {
        // Both sides started together, once the reader has pinned.
        wait(&w.read_done, i);
        w.go.store(i, Release);
        wait(&w.retire_done, i);
    }
    reader.join().unwrap();
    retirer.join().unwrap()
}

/// Without a fence on the leave's side the processors show the pair's
/// outcome: a leave that read the list empty beside a retirement that read
/// its pin. Rounds until some show it, twenty million at most
/// (`litmus::missed_of`). Asked for on x86-64 and on Apple's aarch64, which
/// show it in every run: hosted x86-64 missed 23 to 906 times before the
/// rounds stopped, and Apple's 8,137 to 13,685 times in a million. On ARM
/// Linux the line is read and nothing asked: the leave's unpin is a release
/// store (`stlr`) and its read of the length a relaxed load (`ldr`), which
/// ARMv8 lets pass the store, and Neoverse cores pass it rarely and in
/// bursts, one chunk of a million after several with none: hosted ARM Linux
/// read 12, 10, 1, 2 and 0 misses at 2, 7, 4, 7 and 20 million rounds, so
/// twenty million with none is a draw of the same shape. Under qemu-user,
/// which runs the guest's threads on the host's with a translation that
/// orders their accesses its own way, the outcome is not asked for
/// (`supdb_emulated`); nor under the cover group's instrumentation
/// (`supdb_cover`), whose counter updates between the pair's store and load
/// keep the processors from showing it. Both still run every round.
#[test]
fn a_handles_leave_and_a_retirement_can_miss_each_other() {
    let _alone = litmus::alone();
    let (ran, missed) = litmus::missed_of(20_000_000, |n| rounds(n, Pair::Leave));
    litmus::line(&format!("quiet leave bare: {ran} rounds, {missed} missed"));
    #[cfg(all(
        not(any(supdb_emulated, supdb_cover)),
        any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_os = "macos")
        )
    ))]
    assert!(missed > 0, "the processors never showed the pair's outcome");
}

/// A snapshot's release against the quiet sweep's look, each side
/// sequentially consistent (`Readers::unpin_snapshot`,
/// `Readers::read_in_flight`): the processors never show a release
/// that read the list empty beside a look that read its pin standing,
/// the outcome that would leave the state to a release that does not
/// sweep it. The test group's native ARM legs run it, where a release
/// store and a relaxed load are not ordered.
/// Under fenced pins a read's pin is a plain store, which the look's
/// own barrier makes seen (`Readers::sync_pins` in
/// `sweep_quiet_lists`): the processors never show a read that read
/// the list empty beside a look that read no pin. Where the kernel
/// will not register the barrier the pins fence themselves and there
/// is no pair to test.
#[test]
fn a_fenced_reads_pin_and_the_quiet_sweeps_look_never_miss_each_other() {
    let _alone = litmus::alone();
    if !super::register_membarrier() {
        println!("no membarrier on this kernel: the pins fence themselves");
        return;
    }
    let missed = rounds(ROUNDS, Pair::Asym);
    litmus::line(&format!("quiet asym: {ROUNDS} rounds, {missed} missed"));
    assert_eq!(missed, 0, "a fenced pin and a look that missed each other");
}

/// The same pair without the look's barrier: where a load after the pin's
/// store can pass it, the processors show the outcome the barrier is for.
/// Rounds until some show it, twenty million at most (`litmus::missed_of`),
/// as the leave's test runs; under qemu-user and the cover group's
/// instrumentation the outcome is not asked for (`supdb_emulated`,
/// `supdb_cover`), and the rounds still run. A load can pass the pin on
/// x86-64, where the pin and the reads after it are plain moves, and on
/// aarch64 with RCpc, where an acquiring load is `ldapr`. On aarch64 without
/// it the pin's release store (`stlr`) is followed by its recheck's acquiring
/// load (`ldar`), which ARMv8 orders after it: the read's pin is seen before
/// its next load with or without the look's barrier, and twenty million
/// rounds of hosted ARM Linux showed no miss. There the pair is held to never
/// missing, the order the barrier is not what gives. The code's correctness
/// rests on the barrier as the language model reads it, never on aarch64's
/// choice of instructions for the pin.
#[test]
fn a_fenced_reads_pin_and_a_look_without_its_barrier_can_miss_each_other() {
    let _alone = litmus::alone();
    if !super::register_membarrier() {
        println!("no membarrier on this kernel: the pins fence themselves");
        return;
    }
    let (ran, missed) = litmus::missed_of(20_000_000, |n| rounds(n, Pair::AsymBare));
    litmus::line(&format!("quiet asym bare: {ran} rounds, {missed} missed"));
    #[cfg(all(
        not(any(supdb_emulated, supdb_cover)),
        any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "rcpc")
        )
    ))]
    assert!(missed > 0, "the processors never showed the pair's outcome");
    #[cfg(all(
        not(any(supdb_emulated, supdb_cover)),
        target_arch = "aarch64",
        not(target_feature = "rcpc")
    ))]
    assert_eq!(
        missed, 0,
        "a pin a release store and its recheck an acquiring load, which ARMv8 orders"
    );
}

/// Under qemu-user the outcome is not asked for, as the writer's own write's
/// is not where the pins fence themselves
/// (`the_writers_own_write_and_a_snapshots_close_never_miss_each_other`).
#[test]
fn a_snapshots_release_and_the_quiet_sweeps_look_never_miss_each_other() {
    never_missed(Pair::Release, "release");
}

/// The same of the sweep a handle makes behind an unpin that is no snapshot's.
#[test]
fn a_sweep_behind_an_unpin_and_the_quiet_sweeps_look_never_miss_each_other() {
    never_missed(Pair::Behind, "behind");
}

fn never_missed(pair: Pair, name: &str) {
    let _alone = litmus::alone();
    let missed = rounds(ROUNDS, pair);
    litmus::line(&format!("quiet {name}: {ROUNDS} rounds, {missed} missed"));
    if !cfg!(supdb_emulated) {
        assert_eq!(missed, 0, "an unpin and a look that missed each other");
    }
}

/// The rounds of `n` in which the writer's own write of a shared table
/// (`own_write_begins`), its operation pinned before it, read the table open
/// while the close a snapshot makes (`close_to_writes`, `Reader::still`) found
/// no write in flight; with `barrier` off, the close's flag and its bump with
/// no barrier behind them.
fn own_writes(n: u64, asym: bool, barrier: bool) -> u64 {
    let rd = Readers::new(asym);
    assert_eq!(rd.asym, asym, "premise: the pins fenced as asked");
    let slot = rd.claim().expect("a slot");
    let (word, closed) = (AtomicBool::new(false), AtomicBool::new(false));
    // The round both sides start on, the writer's rounds pinned and ended, and
    // whether it read the table open.
    let (go, ready, ended) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let open = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            for i in 1..=n {
                rd.pin(slot);
                ready.store(i, Release);
                wait(&go, i);
                delay(jitter(i, 1));
                let write = own_write_begins(&word, &rd);
                let saw = !write_reads_closed(&closed);
                open.store(saw, Relaxed);
                ended.store(i, Release);
                // In flight until the close has asked.
                wait(&go, i + n);
                drop(write);
                rd.unpin(slot);
                ended.store(i + n, Release);
                wait(&go, i + 2 * n);
            }
        });
        let mut missed = 0;
        for i in 1..=n {
            wait(&ready, i);
            go.store(i, Release);
            delay(jitter(i, 2));
            if barrier {
                close_to_writes(&closed, &rd);
            } else {
                closed.store(true, SeqCst);
                rd.bump();
            }
            let out = write_is_out(&rd.slots[slot], &word);
            wait(&ended, i);
            missed += u64::from(out && open.load(Relaxed));
            go.store(i + n, Release);
            wait(&ended, i + n);
            closed.store(false, SeqCst);
            go.store(i + 2 * n, Release);
        }
        missed
    })
}

/// The writer's own write of a shared table and the close a snapshot makes of
/// it never miss each other: with the pins fenced by whoever sweeps, the word
/// a plain store the close's barrier makes seen, and with them fencing
/// themselves, both sides sequentially consistent. The second is not asked for
/// under qemu-user (`supdb_emulated`), where the rounds still run: version 8.2
/// on x86-64 puts no barrier between a releasing store and the acquiring load
/// after it, which ARMv8 orders, and the same pair in C, with nothing of the
/// store's, missed two to three times in five million rounds.
#[test]
fn the_writers_own_write_and_a_snapshots_close_never_miss_each_other() {
    let _alone = litmus::alone();
    for asym in [true, false] {
        if asym && !super::register_membarrier() {
            println!("no membarrier on this kernel: the pins fence themselves");
            continue;
        }
        let missed = own_writes(litmus::ROUNDS, asym, true);
        litmus::line(&format!(
            "own write, asym {asym}: {} rounds, {missed} missed",
            litmus::ROUNDS
        ));
        if asym || !cfg!(supdb_emulated) {
            assert_eq!(missed, 0, "a write and a close that missed each other");
        }
    }
}

/// The same pair without the close's barrier, whose outcome the processors
/// show where a load can pass the store before it: rounds until some show it,
/// asked for as the fenced pin's is
/// (`a_fenced_reads_pin_and_a_look_without_its_barrier_can_miss_each_other`).
#[test]
fn the_writers_own_write_and_a_close_without_its_barrier_can_miss_each_other() {
    let _alone = litmus::alone();
    if !super::register_membarrier() {
        println!("no membarrier on this kernel: the pins fence themselves");
        return;
    }
    let (ran, missed) = litmus::missed_of(20_000_000, |n| own_writes(n, true, false));
    litmus::line(&format!("own write bare: {ran} rounds, {missed} missed"));
    #[cfg(all(not(any(supdb_emulated, supdb_cover)), target_arch = "x86_64"))]
    assert!(missed > 0, "the processors never showed the pair's outcome");
}

/// A store opened fences for its pins as the one made did, by what its
/// options ask (`Options::sweep_fences`): an open that made its reader table
/// for the replay alone left every pin of a reopened store its own fence.
#[test]
fn a_store_opened_fences_as_the_one_made_did() {
    use super::super::{Atomicity, Db, Options, SyncPolicy};
    let there = super::register_membarrier();
    for (atomicity, asym_pins) in [
        (Atomicity::Write, false),
        (Atomicity::Batch, true),
        (Atomicity::Batch, false),
    ] {
        let asks = atomicity == Atomicity::Write || asym_pins;
        let opts = || Options {
            atomicity,
            asym_pins,
            sync: SyncPolicy::Unlogged,
            ..Options::default()
        };
        let d = crate::scratch::path("fences-reopened");
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(&d, opts()).unwrap();
        assert_eq!(db.r.shared.readers.asym, asks && there, "made");
        db.put(b"k", b"v");
        db.close().unwrap();
        let db = Db::open(&d, opts()).unwrap();
        assert_eq!(db.r.shared.readers.asym, asks && there, "opened");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
