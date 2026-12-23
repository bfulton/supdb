use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::Arc;

/// The store-buffering litmus of `Wakers`: a waiter names itself and
/// reads the condition (`Waiting::arm`) while a changer writes the
/// condition and reads the names (`Wakers::wake`), the two started
/// together round after round. The outcome the fences forbid is the
/// waiter reading the condition unchanged and the changer finding no
/// waiter: the wait would sleep to its floor. Without either fence,
/// each side's read passes its own write in the store buffer, and x86
/// showed that outcome 9 to 3,230 times in 200,000 rounds; the test
/// runs a million, or three seconds where the box is slow.
/// The rounds run, those in which each side saw the other's write,
/// and those missed; `FENCED` false runs the bare copy
/// (`Waiting::arm_in`, `Wakers::wake_in`).
fn wake_rounds<const FENCED: bool>() -> (usize, usize, usize) {
    const ROUNDS: usize = 1_000_000;
    const STOP: usize = usize::MAX;
    let wakers = Arc::new(Wakers::<1>::new());
    let cond = Arc::new(AtomicBool::new(false));
    let go = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(AtomicBool::new(false));
    let found = Arc::new(AtomicBool::new(false));
    let waiter = {
        let (wakers, cond, go, done, seen) = (
            wakers.clone(),
            cond.clone(),
            go.clone(),
            done.clone(),
            seen.clone(),
        );
        std::thread::spawn(move || {
            let mut held = None;
            for r in 1.. {
                let g = spin_to(&go, r);
                if g == STOP {
                    break;
                }
                // Last round's wait left only now that its changer is
                // done, as a waiter that parks would leave it.
                drop(held.take());
                let w = wakers.enter();
                w.arm_in::<FENCED>();
                seen.store(cond.load(AtomicOrdering::Relaxed), AtomicOrdering::Relaxed);
                held = Some(w);
                done.fetch_add(1, AtomicOrdering::AcqRel);
            }
        })
    };
    let changer = {
        let (wakers, cond, go, done, found) = (
            wakers.clone(),
            cond.clone(),
            go.clone(),
            done.clone(),
            found.clone(),
        );
        std::thread::spawn(move || {
            for r in 1.. {
                if spin_to(&go, r) == STOP {
                    break;
                }
                let before = wakers.woken.load(AtomicOrdering::Relaxed);
                cond.store(true, AtomicOrdering::Relaxed);
                wakers.wake_in::<FENCED>();
                let woke = wakers.woken.load(AtomicOrdering::Relaxed) != before;
                found.store(woke, AtomicOrdering::Relaxed);
                done.fetch_add(1, AtomicOrdering::AcqRel);
            }
        })
    };
    let (mut missed, mut both, mut rounds) = (0usize, 0usize, 0usize);
    let began = std::time::Instant::now();
    for r in 1..=ROUNDS {
        if began.elapsed() > std::time::Duration::from_secs(3) {
            break;
        }
        rounds = r;
        cond.store(false, AtomicOrdering::Relaxed);
        done.store(0, AtomicOrdering::Relaxed);
        go.store(r, AtomicOrdering::Release);
        while done.load(AtomicOrdering::Acquire) < 2 {
            std::hint::spin_loop();
        }
        let (s, f) = (
            seen.load(AtomicOrdering::Relaxed),
            found.load(AtomicOrdering::Relaxed),
        );
        missed += usize::from(!s && !f);
        both += usize::from(s && f);
    }
    go.store(STOP, AtomicOrdering::Release);
    waiter.join().unwrap();
    changer.join().unwrap();
    // The rounds raced: in some each side saw the other's write, so
    // the two were not run one after the other.
    (rounds, both, missed)
}

#[test]
fn a_wake_reaches_a_waiter_whose_condition_it_changed() {
    let _alone = crate::db::spin_alone();
    let (rounds, both, missed) = wake_rounds::<true>();
    litmus_line(&format!(
        "wake: {rounds} rounds, {missed} missed, {both} both seen"
    ));
    assert_eq!(
        missed, 0,
        "a waiter read its condition unchanged and its changer found no waiter"
    );
}

/// The pair without its fences (`Waiting::arm_in`, `Wakers::wake_in`):
/// the name and the condition are plain stores, which the loads after
/// them may pass on x86-64 and aarch64 both. Runs of three seconds
/// until one shows it, twenty at most; under qemu-user and the cover
/// group's instrumentation the outcome is not asked for
/// (`supdb_emulated`, `supdb_cover`), and the rounds still run.
#[test]
fn a_wake_and_a_waiter_without_the_fences_can_miss_each_other() {
    let _alone = crate::db::spin_alone();
    let (mut ran, mut missed, mut runs) = (0, 0, 0);
    while missed == 0 && runs < 20 {
        let (r, _, m) = wake_rounds::<false>();
        ran += r;
        missed += m;
        runs += 1;
    }
    litmus_line(&format!("wake bare: {ran} rounds, {missed} missed"));
    #[cfg(not(any(supdb_emulated, supdb_cover)))]
    assert!(missed > 0, "the processors never showed the pair's outcome");
}

/// Spun until `go` reads `r` or the stop, which is returned.
fn spin_to(go: &AtomicUsize, r: usize) -> usize {
    loop {
        let g = go.load(AtomicOrdering::Acquire);
        if g == r || g == usize::MAX {
            return g;
        }
        std::hint::spin_loop();
    }
}

/// A seal's thread that ends without naming its segments -- its job
/// failed -- wakes the join waiting on it (`SealEnd`), which reads
/// the end and joins it; its handle reads finished only after the
/// thread's exit, which the wake precedes, so the wait reads the end
/// the thread set (`SealReadable::ended`).
#[test]
fn a_seal_thread_that_ends_unnamed_wakes_its_join() {
    let dir = std::env::temp_dir().join(format!("supdb-next-seal-end-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(
        &dir,
        Options {
            publish_in_background: false,
            ..Options::default()
        },
    )
    .unwrap();
    // SAFETY: nothing else of the store runs to replace the state.
    let table = unsafe { &*db.shared.state.load(AtomicOrdering::Acquire) }
        .mem
        .clone();
    // The job ends once the join has parked on it, counted from before
    // the hand, or at a deadline past which the test fails on its
    // count; the join's one way out its wake (`Reader::set_wait_floor`).
    db.set_wait_floor(WAKE_TEST_FLOOR);
    let before = db.wake_counts().seal;
    let shared = db.shared.clone();
    let _ = db
        .hand_seal(
            move |_| {
                let t = std::time::Instant::now();
                crate::bytes::wait_for("the join's park, or the deadline", || {
                    shared.seal_wakers.counts().0 > before.0 || t.elapsed() >= WAKE_TEST_DEADLINE
                });
                Err(err("a seal that fails before it names anything"))
            },
            table,
            Vec::new(),
            None,
            false,
        )
        .unwrap();
    assert!(db.land_seal().is_err(), "the seal's failure answered");
    let after = db.wake_counts().seal;
    assert!(after.0 > before.0, "the join waited for the seal");
    assert!(
        after.1 > before.1,
        "the seal's end woke its join: {} parks, {} wakes",
        after.0 - before.0,
        after.1 - before.1
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
