//! An allocator that counts what it hands out: the process's live bytes,
//! their peak and the largest one allocation, and the same by thread. A
//! binary that names this module counts every allocation it makes, so a test
//! that reads the counts is alone in its binary, or its binary's other tests
//! are ignored.
#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

pub struct Counting;
pub static LIVE: AtomicIsize = AtomicIsize::new(0);
pub static PEAK: AtomicIsize = AtomicIsize::new(0);
pub static BIG: AtomicIsize = AtomicIsize::new(0);
pub static BIG_FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(2 << 20);

const T: usize = 4096;
static TLIVE: [AtomicIsize; T] = [const { AtomicIsize::new(0) }; T];
static TPEAK: [AtomicIsize; T] = [const { AtomicIsize::new(0) }; T];
static TNAME: [std::sync::atomic::AtomicU64; T] =
    [const { std::sync::atomic::AtomicU64::new(0) }; T];
static TNAME2: [std::sync::atomic::AtomicU64; T] =
    [const { std::sync::atomic::AtomicU64::new(0) }; T];
static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
thread_local! { static IDX: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn idx() -> usize {
    IDX.with(|c| {
        let mut i = c.get();
        if i == 0 {
            i = NEXT.fetch_add(1, Ordering::Relaxed).min(T - 1);
            c.set(i);
            let mut name = [0u8; 16];
            // SAFETY: the thread's name into a buffer of the sixteen bytes the call writes.
            unsafe { libc::prctl(libc::PR_GET_NAME, name.as_mut_ptr()) };
            TNAME[i].store(
                u64::from_le_bytes(name[..8].try_into().unwrap()),
                Ordering::Relaxed,
            );
            TNAME2[i].store(
                u64::from_le_bytes(name[8..].try_into().unwrap()),
                Ordering::Relaxed,
            );
        }
        i
    })
}

pub static TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TRACED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
thread_local! { static INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn big(n: isize) {
    if n < BIG_FROM.load(Ordering::Relaxed) as isize || !TRACE.load(Ordering::Relaxed) {
        return;
    }
    if INSIDE.with(|c| c.replace(true)) {
        return;
    }
    if TRACED.fetch_add(1, Ordering::Relaxed) < 60 {
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let frames: Vec<&str> = bt
            .lines()
            .filter(|l| l.contains("supdb::") && !l.contains("alloc_peaks"))
            .map(|l| l.trim())
            .take(7)
            .collect();
        let i = idx();
        let mut name = [0u8; 8];
        name.copy_from_slice(&TNAME[i].load(Ordering::Relaxed).to_le_bytes());
        eprintln!(
            "probe-big {:6.2} MB on {} (thread live {:6.2} MB): {}",
            n as f64 / 1e6,
            String::from_utf8_lossy(&name),
            TLIVE[i].load(Ordering::Relaxed) as f64 / 1e6,
            frames.join(" < ")
        );
    }
    INSIDE.with(|c| c.set(false));
}

fn add(n: isize) {
    big(n);
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
    let i = idx();
    let t = TLIVE[i].fetch_add(n, Ordering::Relaxed) + n;
    TPEAK[i].fetch_max(t, Ordering::Relaxed);
}

fn sub(n: isize) {
    LIVE.fetch_sub(n, Ordering::Relaxed);
    TLIVE[idx()].fetch_sub(n, Ordering::Relaxed);
}

/// The threads' peaks since the last call, by name, summed over the threads of a name and the most of one.
pub fn threads(what: &str) {
    let mut by: std::collections::BTreeMap<String, (usize, isize, isize)> = Default::default();
    for i in 1..NEXT.load(Ordering::Relaxed).min(T) {
        let p = TPEAK[i].swap(TLIVE[i].load(Ordering::Relaxed), Ordering::Relaxed);
        let mut name = [0u8; 16];
        name[..8].copy_from_slice(&TNAME[i].load(Ordering::Relaxed).to_le_bytes());
        name[8..].copy_from_slice(&TNAME2[i].load(Ordering::Relaxed).to_le_bytes());
        let n = String::from_utf8_lossy(&name)
            .trim_end_matches('\0')
            .to_string();
        let e = by.entry(n).or_insert((0, 0, 0));
        if p > (1 << 20) {
            e.0 += 1;
            e.1 += p;
            e.2 = e.2.max(p);
        }
    }
    for (n, (k, sum, most)) in by {
        if k > 0 {
            eprintln!("probe     {what}: thread {n:16} over 1 MB in {k:3} threads, most {:6.2} MB, mean {:6.2} MB", most as f64 / 1e6, sum as f64 / 1e6 / k as f64);
        }
    }
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            add(l.size() as isize);
            BIG.fetch_max(l.size() as isize, Ordering::Relaxed);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            add(l.size() as isize);
            BIG.fetch_max(l.size() as isize, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        sub(l.size() as isize);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            add(new as isize - l.size() as isize);
            BIG.fetch_max(new as isize, Ordering::Relaxed);
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;
