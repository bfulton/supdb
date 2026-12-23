//! What the library's litmus tests share, on both sides of the wall between
//! the forms and the encryption: two threads each write one word and read
//! the other's, round after round, and the rounds whose outcome a fence
//! forbids are counted.
//!
//! A litmus ends at a count of rounds, never at a clock: a machine with more
//! to run than it has processors takes longer over the same rounds, and says
//! as much with them. Its waits are `until`'s.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The looks a wait takes before it gives its core up between them: more
/// than the other side's part of a round takes on a core of its own, so that
/// a round between two running threads has no call to the kernel in it.
const SPINS: u32 = 10_000;

/// How long one wait may take before it is a hang.
const HANG: Duration = Duration::from_secs(300);

/// The litmus tests one at a time: two at once on a machine of four cores
/// leave a round's threads descheduled a quantum at a time.
pub(crate) fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A litmus's rounds and misses, one line on the process's standard error,
/// written there itself rather than through `eprintln!`, which the test
/// harness captures: so every litmus's counts, fenced and bare, stand in the
/// hosted logs whether it passed or not, and the arm64 jobs' are read from
/// them.
pub(crate) fn line(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "litmus {line}");
}

/// Looked at until `met`: spun, and past `SPINS` looks yielded, so that a
/// thread of the round that is off its core is given this one's.
pub(crate) fn until(mut met: impl FnMut() -> bool) {
    for _ in 0..SPINS {
        if met() {
            return;
        }
        std::hint::spin_loop();
    }
    let began = Instant::now();
    while !met() {
        assert!(began.elapsed() < HANG, "a round that does not end");
        std::thread::yield_now();
    }
}

/// The rounds a fenced litmus runs: many times those its bare copy shows
/// the outcome in.
pub(crate) const ROUNDS: u64 = 1_000_000;

/// The rounds a bare litmus runs between two looks at what it missed.
const RUN: u64 = 100_000;

/// A bare litmus, `f` given the rounds to run and answering those missed:
/// `RUN` at a time until some are missed or `most` have run, or no more than
/// `ROUNDS` under qemu-user and under the cover and tsan groups'
/// instrumentation, which hide most of the outcomes. The rounds run and those
/// missed.
pub(crate) fn missed_of(most: u64, mut f: impl FnMut(u64) -> u64) -> (u64, u64) {
    let most = if cfg!(any(supdb_emulated, supdb_cover, supdb_tsan)) {
        most.min(ROUNDS)
    } else {
        most
    };
    let (mut ran, mut missed) = (0, 0);
    while missed == 0 && ran < most {
        missed += f(RUN);
        ran += RUN;
    }
    (ran, missed)
}
