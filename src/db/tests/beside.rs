//! What holds a test's writes beside its readers' reads.
//!
//! Each reader says what it has read so far after every pass of its own (a
//! read, a scan, a walk of the keys), and a writer waits, at every stretch of
//! its writes, until every reader has read a whole pass begun after the
//! stretch (`Beside::through`). A reader nobody waits for reads what the
//! scheduler gives it: on a loaded machine its thread may first run once the
//! writes are done, and the test then holds nothing.
//!
//! The readers read nothing before a writer first waits for them, so a test
//! whose writers wait for no reader has readers that read nothing, on every
//! run, and fails.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

pub struct Beside {
    read: Vec<AtomicU64>,
    ended: Vec<AtomicBool>,
    waited_for: AtomicBool,
}

/// A reader's thread, running: dropped at its end, by its return or a
/// failure of its own, so that no writer waits on a reader that is gone.
pub struct Reading<'a>(&'a AtomicBool);

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.0.store(true, SeqCst);
    }
}

impl Beside {
    pub fn new(readers: usize) -> Beside {
        Beside {
            read: (0..readers).map(|_| Default::default()).collect(),
            ended: (0..readers).map(|_| Default::default()).collect(),
            waited_for: AtomicBool::new(false),
        }
    }

    /// Reader `r`'s start, before its first read: it waits here for a
    /// writer's first wait, or for the stop where no writer waits at all.
    pub fn reader(&self, r: usize, stop: &AtomicBool) -> Reading<'_> {
        while !self.waited_for.load(SeqCst) && !stop.load(SeqCst) {
            std::thread::yield_now();
        }
        Reading(&self.ended[r])
    }

    /// What reader `r` has read so far, said after each of its passes. A
    /// pass that read nothing says what the pass before it did, and is none
    /// to a writer.
    pub fn read(&self, r: usize, so_far: u64) {
        self.read[r].store(so_far, SeqCst);
    }

    /// A writer's wait, until every reader has ended two more passes, the
    /// second of them begun after this call. A reader that has ended is not
    /// waited for; its join says how it ended.
    pub fn through(&self) {
        self.waited_for.store(true, SeqCst);
        let mut seen: Vec<u64> = self.read.iter().map(|r| r.load(SeqCst)).collect();
        for _ in 0..2 {
            for (r, seen) in seen.iter_mut().enumerate() {
                while self.read[r].load(SeqCst) == *seen && !self.ended[r].load(SeqCst) {
                    std::thread::yield_now();
                }
                *seen = self.read[r].load(SeqCst);
            }
        }
    }
}
