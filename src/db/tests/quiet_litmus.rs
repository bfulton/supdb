use super::{Readers, RetireList};
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::Arc;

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
/// (`Readers::unpin_snapshot`, then `RetireList::len_quiet`) against the
/// push and the quiet sweep's look (`Readers::read_in_flight`).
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
    Asym,
    AsymBare,
}

/// `at` waited for until it reads `v`: spun, then yielded, so that the
/// three threads of a round beside the other tests' do not hold cores
/// that the one they wait for needs.
fn wait(at: &AtomicU64, v: u64) {
    let mut spins = 0u32;
    while at.load(Acquire) != v {
        if spins < 256 {
            spins += 1;
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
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
            let len = if pair == Pair::Leave {
                // The leave: the unpin, and the gate after it.
                r.rd.unpin(slot);
                r.list.len()
            } else {
                // The release (`release_and_sweep`): the unpin, and the
                // lengths read.
                r.rd.unpin_snapshot(&r.rd.slots[slot]);
                r.list.len_quiet()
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
            t.list.push(i, *item);
            if pair == Pair::Asym {
                t.rd.sync_pins();
            }
            let pinned = if pair == Pair::Leave {
                t.rd.walk_pins() != u64::MAX
            } else {
                t.rd.read_in_flight(u64::MAX, |_| false)
            };
            wait(&t.read_done, i + n);
            let missed_here = if asym {
                // The look read no pin while the read read the list
                // empty: the loop sleeps on what the read holds.
                !pinned && t.saw_len.load(Relaxed) == 0
            } else {
                pinned && t.saw_len.load(Relaxed) == 0
            };
            if missed_here {
                missed += 1;
            }
            if asym {
                t.rd.unpin_at(&t.rd.slots[slot]);
            }
            // Nothing pinned now: the round's item freed before the next.
            t.list.sweep(|low| t.rd.oldest_for(low));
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
/// outcome: a leave that read the list empty beside a retirement that
/// read its pin. Rounds of a million until one shows it, twenty at
/// most. Asked for on x86-64 and on Apple's aarch64, which show it in
/// every run: hosted x86-64 missed 23 to 906 times before the rounds
/// stopped, and Apple's 8,137 to 13,685 times in a million. On ARM
/// Linux the line is read and nothing asked: the leave's unpin is a
/// release store (`stlr`) and its read of the length a relaxed load
/// (`ldr`), which ARMv8 lets pass the store, and Neoverse cores pass it
/// rarely and in bursts, one chunk of a million after several with
/// none: hosted ARM Linux read 12, 10, 1, 2 and 0 misses at 2, 7, 4, 7
/// and 20 million rounds, so twenty million with none is a draw of the
/// same shape. Under qemu-user, which runs the guest's threads on the
/// host's with a translation that orders their accesses its own way,
/// the outcome is not asked for (`supdb_emulated`); nor under the cover
/// group's instrumentation (`supdb_cover`), whose counter updates
/// between the pair's store and load keep the processors from showing
/// it. Both still run every round.
#[test]
fn a_handles_leave_and_a_retirement_can_miss_each_other() {
    let _alone = crate::db::spin_alone();
    let (mut ran, mut missed) = (0, 0);
    while missed == 0 && ran < 20_000_000 {
        missed += rounds(1_000_000, Pair::Leave);
        ran += 1_000_000;
    }
    crate::db::litmus_line(&format!("quiet leave bare: {ran} rounds, {missed} missed"));
    assert!(missed > 0 || ran == 20_000_000, "the rounds ran: {ran}");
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
    let _alone = crate::db::spin_alone();
    if !super::register_membarrier() {
        println!("no membarrier on this kernel: the pins fence themselves");
        return;
    }
    let missed = rounds(2_000_000, Pair::Asym);
    crate::db::litmus_line(&format!("quiet asym: 2000000 rounds, {missed} missed"));
    assert_eq!(missed, 0, "a fenced pin and a look that missed each other");
}

/// The same pair without the look's barrier: where a load after the
/// pin's store can pass it, the processors show the outcome the barrier
/// is for. Rounds of a million until one shows it, twenty at most, as
/// the leave's test runs; under qemu-user and the cover group's
/// instrumentation the outcome is not asked for (`supdb_emulated`,
/// `supdb_cover`), and the rounds still run. A load can pass the pin
/// on x86-64, where the pin and the reads after it are plain moves,
/// and on aarch64 with RCpc,
/// where an acquiring load is `ldapr`. On aarch64 without it the pin's
/// release store (`stlr`) is followed by its recheck's acquiring load
/// (`ldar`), which ARMv8 orders after it: the read's pin is seen before
/// its next load with or without the look's barrier, and twenty
/// million rounds of hosted ARM Linux showed no miss. There the pair is
/// held to never missing, the order the barrier is not what gives. The
/// code's correctness rests on the barrier as the language model reads
/// it, never on aarch64's choice of instructions for the pin.
#[test]
fn a_fenced_reads_pin_and_a_look_without_its_barrier_can_miss_each_other() {
    let _alone = crate::db::spin_alone();
    if !super::register_membarrier() {
        println!("no membarrier on this kernel: the pins fence themselves");
        return;
    }
    let (mut ran, mut missed) = (0, 0);
    while missed == 0 && ran < 20_000_000 {
        missed += rounds(1_000_000, Pair::AsymBare);
        ran += 1_000_000;
    }
    crate::db::litmus_line(&format!("quiet asym bare: {ran} rounds, {missed} missed"));
    assert!(missed > 0 || ran == 20_000_000, "the rounds ran: {ran}");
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

#[test]
fn a_snapshots_release_and_the_quiet_sweeps_look_never_miss_each_other() {
    let _alone = crate::db::spin_alone();
    let missed = rounds(2_000_000, Pair::Release);
    crate::db::litmus_line(&format!("quiet release: 2000000 rounds, {missed} missed"));
    assert_eq!(missed, 0, "a release and a look that missed each other");
}
