//! The limit on a timed pass's length, where a run sets one
//! (`run::Plan::pass_limit_secs`, `bench run --pass-limit SECS`): a mix past
//! it stops at its next hundredth operation, and its cell is the operations
//! it made over the seconds it ran. For a run of an arm whose passes would
//! otherwise run for hours: the first version's (`v0`), whose every read
//! after a write takes a checkpoint and a reader of the whole store.
//!
//! The limit is one for every arm of the run, read at the same points of
//! the same loops: in the mixes, single-threaded (`run::ycsb_w`) and on
//! several threads (`run::threaded_mix_w`), every `CHECK_EVERY` operations
//! a thread, from the pass's own start. Where no limit is set the loops are
//! the ones without the check, compiled apart (`run::ycsb_w`'s `CUT`), so
//! a row of the series pays nothing for it. Every pass the limit cut is
//! printed as it ends (`passcut`) and named in the row (`row::Cut`), and
//! the row records the limit.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The operations between two reads of the clock in a pass under a limit:
/// a commit's worth in the mixes (`run::YCSB_BATCH`).
pub const CHECK_EVERY: u64 = 100;

/// The limit in nanoseconds, zero for none: the process's, set from its
/// plan before its passes (`set`).
static LIMIT_NS: AtomicU64 = AtomicU64::new(0);

/// The passes cut since the last `take`: the phase, the operations it
/// made, its count, and its seconds.
static CUTS: Mutex<Vec<(String, u64, u64, f64)>> = Mutex::new(Vec::new());

/// The process's limit, from its plan: none, or the seconds.
pub fn set(secs: Option<f64>) {
    let ns = secs.map_or(0, |s| (s * 1e9) as u64);
    LIMIT_NS.store(ns, Ordering::Relaxed);
}

/// Whether a limit is set.
pub fn on() -> bool {
    LIMIT_NS.load(Ordering::Relaxed) != 0
}

/// When a pass that started at `start` is past the limit.
#[derive(Clone, Copy, Debug)]
pub struct Deadline(Option<Instant>);

impl Deadline {
    pub fn from(start: Instant) -> Deadline {
        let ns = LIMIT_NS.load(Ordering::Relaxed);
        Deadline((ns != 0).then(|| start + Duration::from_nanos(ns)))
    }

    /// Past it: one read of the clock.
    #[inline]
    pub fn passed(&self) -> bool {
        self.0.is_some_and(|at| Instant::now() >= at)
    }
}

/// A pass the limit cut: printed now and kept for the row (`take`).
pub fn record(arm: &str, phase: &str, size: u64, made: u64, count: u64, secs: f64) {
    eprintln!(
        "passcut {arm} {phase} at {size} keys: {made} of {count} operations in {secs:.1} s, \
         the cell over those"
    );
    CUTS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((phase.to_string(), made, count, secs));
}

/// The passes cut since the last call, which a pass's arm and rep name
/// (`run::one_pass`).
pub fn take() -> Vec<(String, u64, u64, f64)> {
    std::mem::take(&mut *CUTS.lock().unwrap_or_else(|e| e.into_inner()))
}
