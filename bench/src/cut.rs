//! The limit on a timed pass's length, where a run sets one
//! (`run::Plan::pass_limit_secs`, `bench run --pass-limit SECS`): a mix past
//! it stops at its next hundredth operation, and its cell is the operations
//! it made over the seconds it ran. For a run of an arm whose passes would
//! otherwise run for hours: the first version's (`v0`), whose every read
//! after a write takes a checkpoint and a reader of the whole store.
//!
//! The limit is one for every arm of the run, read at the same points of
//! the same loops: in the mixes, single-threaded (`run::mix_w`) and on
//! several threads (`run::threaded_mix_w`), every `CHECK_EVERY` operations
//! a thread, from the pass's own start. Where no limit is set the loops are
//! the ones without the check, compiled apart (`run::mix_w`'s `CUT`), so
//! a row of the series pays nothing for it. Every pass the limit cut is
//! printed as it ends (`passcut`) and named in the row (`row::Cut`), and
//! the row records the limit.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The operations between two reads of the clock in a pass under a limit:
/// a commit's worth in the mixes (`run::MIX_BATCH`).
pub const CHECK_EVERY: u64 = 100;

/// The limit in nanoseconds, zero for none: the process's, set from its
/// plan before its passes (`set`).
static LIMIT_NS: AtomicU64 = AtomicU64::new(0);

/// Whether the limit is the pass's whole length, its count made or not
/// (`end_at`).
static WHOLE: AtomicBool = AtomicBool::new(false);

/// The passes cut since the last `take`: the phase, the operations it
/// made, its count, and its seconds.
static CUTS: Mutex<Vec<(String, u64, u64, f64)>> = Mutex::new(Vec::new());

/// The process's limit, from its plan: none, or the seconds.
pub fn set(secs: Option<f64>) {
    let ns = secs.map_or(0, |s| (s * 1e9) as u64);
    LIMIT_NS.store(ns, Ordering::Relaxed);
}

/// Every pass from here on ends at `secs`, its count made or not: a long
/// pass (`long`), whose length is what it is and whose count only says how
/// many keys it may insert.
pub fn end_at(secs: f64) {
    set(Some(secs));
    WHOLE.store(true, Ordering::Relaxed);
}

/// Whether a limit is set.
pub fn on() -> bool {
    #[cfg(test)]
    if AFTER.get().is_some() {
        return true;
    }
    LIMIT_NS.load(Ordering::Relaxed) != 0
}

#[cfg(test)]
thread_local! {
    /// The seam a test cuts this thread's passes at: the operations after
    /// which the limit is past, by no clock and in no other test's passes.
    /// A pass on several threads carries it to them (`after`).
    pub(crate) static AFTER: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Where the limit cuts a pass: short of its count, once it is past the
/// limit. A thread that has made its share goes on to the pass's minimum as
/// it would with no limit.
#[derive(Clone, Copy, Debug)]
pub struct Deadline {
    at: Option<Instant>,
    count: u64,
    whole: bool,
    #[cfg(test)]
    after: Option<u64>,
}

impl Deadline {
    /// Of a pass of `count` operations, one thread's, that started at
    /// `start`.
    pub fn of(start: Instant, count: u64) -> Deadline {
        let ns = LIMIT_NS.load(Ordering::Relaxed);
        let at = (ns != 0).then(|| start + Duration::from_nanos(ns));
        Deadline {
            at,
            count,
            whole: WHOLE.load(Ordering::Relaxed),
            #[cfg(test)]
            after: AFTER.get(),
        }
    }

    /// Whether the pass stops at `done` operations: one read of the clock.
    #[inline]
    pub fn cuts(&self, done: u64) -> bool {
        #[cfg(test)]
        if let Some(after) = self.after {
            return done < self.count && done >= after;
        }
        (self.whole || done < self.count) && self.at.is_some_and(|at| Instant::now() >= at)
    }
}

/// A pass the limit cut: printed now and kept for the row (`take`).
pub fn record(arm: &str, phase: &str, size: u64, made: u64, count: u64, secs: f64) {
    eprintln!(
        "passcut {arm} {phase} at {size} keys: {made} of {count} operations in {secs:.1} s, \
         the cell over those"
    );
    #[cfg(test)]
    if AFTER.get().is_some() {
        return;
    }
    CUTS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((phase.to_string(), made, count, secs));
}

/// The passes cut since the last call, which a pass's arm and rep name
/// (`run::one_pass`).
pub fn take() -> Vec<(String, u64, u64, f64)> {
    std::mem::take(&mut *CUTS.lock().unwrap_or_else(|e| e.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pass past the limit is cut short of its count and never at it: the
    /// clock is read at a pass's last operation too, and one that ended as
    /// the limit passed was named as cut at its whole count.
    #[test]
    fn a_pass_that_made_its_count_is_not_cut() {
        let now = Instant::now();
        let whole = |at, whole| Deadline {
            at,
            count: 200,
            whole,
            after: None,
        };
        let of = |at| whole(at, false);
        let cut = |d: Deadline| [100, 199, 200, 300].map(|done| d.cuts(done));
        assert_eq!(cut(of(Some(now))), [true, true, false, false]);
        let later = now + Duration::from_secs(3600);
        assert_eq!(cut(of(Some(later))), [false; 4]);
        assert_eq!(cut(of(None)), [false; 4]);
        // A pass whose length is the limit ends there past its count too,
        // and not before.
        assert_eq!(cut(whole(Some(now), true)), [true; 4]);
        assert_eq!(cut(whole(Some(later), true)), [false; 4]);
    }
}
