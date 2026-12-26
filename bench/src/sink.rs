//! Where a read puts a value longer than the fixed buffer `consume` has: the
//! suite's (`engines`) and the first engine's library's (`vendor/v0`), which
//! compiles this file as its own.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const PAGE: usize = 4096;

/// Where in its page every thread's `Sink` starts, from its next value on.
static START: AtomicUsize = AtomicUsize::new(1024);

pub fn start() -> usize {
    START.load(Relaxed)
}

pub fn start_at(place: usize) {
    START.store(place % PAGE, Relaxed);
}

/// A buffer whose start is at one place of its page (`start_at`) however far
/// it has grown. A copy's speed depends on that place: whether the bytes cross
/// into the next page, and how far into its page the value itself starts. A
/// vector's place is what the blocks before it made it, one in one build and
/// another in the next, or one of two by which thread came first.
pub struct Sink {
    room: Vec<u8>,
    /// Where in `room` the buffer starts, the length of what it holds, and the
    /// `start` it was made for.
    at: usize,
    len: usize,
    place: usize,
}

impl Sink {
    pub const fn new() -> Sink {
        Sink {
            room: Vec::new(),
            at: 0,
            len: 0,
            place: 0,
        }
    }

    pub fn take(&mut self, v: &[u8]) {
        if self.room.len() < self.at + v.len() || self.place != start() {
            self.make(v.len());
        }
        self.room[self.at..][..v.len()].copy_from_slice(v);
        self.len = v.len();
    }

    #[cold]
    fn make(&mut self, len: usize) {
        // Twice what is asked, so that values a little longer each time do not
        // each make a buffer, and a page to choose the start in.
        self.room = vec![0; 2 * len + PAGE];
        self.place = start();
        self.at = self.place.wrapping_sub(self.room.as_ptr() as usize) % PAGE;
    }

    pub fn holds(&self) -> &[u8] {
        &self.room[self.at..][..self.len]
    }
}
