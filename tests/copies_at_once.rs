//! What several handles' scans hold in the allocator together where each
//! comes to copy the same hot wide block at one time: the builds in progress
//! are held to half of the block cache's budget between them. Its own test
//! binary because it counts every allocation of the process.
#![cfg(target_os = "linux")]

mod common;
use common::kv;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Barrier;
use supdb::{Db, Options};

struct Counting;

/// The bytes the process has taken less those it gave back, and the most of
/// them since `PEAK` was last set.
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

fn add(n: isize) {
    let live = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        add(l.size() as isize);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        add(-(l.size() as isize));
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        // Both blocks stand while one is copied into the other.
        add(new as isize);
        add(-(l.size() as isize));
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

const BUDGET: usize = 64 << 20;
const FROM: usize = 30_000;
const TAIL: usize = 80_000;

fn key(i: usize) -> Vec<u8> {
    format!("k{i:09}").into_bytes()
}

/// The most the process held past what it held once every handle was warm,
/// over rounds of `handles` whole scans of the tail begun together, and the
/// copies the handles hold after them.
fn rounds(handles: usize) -> (usize, usize) {
    let d = common::scratch_name(&format!("copies-at-once-{handles}"));
    let opts = Options {
        // The allocator's, which is what is counted here.
        form_pool: false,
        scan_cache_bytes: BUDGET,
        seal_bytes: 1 << 30,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..5000 {
        db.put(&key(i), b"base");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for i in FROM..FROM + TAIL {
        db.put(&key(i), &(i as u64).to_le_bytes());
    }
    db.commit().unwrap();
    let readers: Vec<_> = (0..handles).map(|_| db.reader().unwrap()).collect();
    // Warm, measured from, and each round begun: every handle's thread and
    // the one that reads the count meet at each.
    let meet = Barrier::new(handles + 1);
    let (base, copied) = std::thread::scope(|s| {
        let scans: Vec<_> = readers
            .into_iter()
            .map(|r| {
                let meet = &meet;
                s.spawn(move || {
                    r.scan(&key(FROM), 10, kv(&mut |_, _| {})).unwrap();
                    meet.wait();
                    meet.wait();
                    for _ in 0..4 {
                        meet.wait();
                        let mut next = FROM;
                        let mut each = |k: &[u8], v: &[u8]| {
                            assert!(k == key(next) && v == (next as u64).to_le_bytes());
                            next += 1;
                        };
                        let n = r.scan(&key(FROM), usize::MAX, kv(&mut each)).unwrap();
                        assert_eq!(n, TAIL);
                    }
                    usize::from(r.block_cache_wide() == 0)
                })
            })
            .collect();
        meet.wait();
        let base = LIVE.load(Ordering::Relaxed);
        PEAK.store(base, Ordering::Relaxed);
        meet.wait();
        for _ in 0..4 {
            meet.wait();
        }
        let copied = scans.into_iter().map(|s| s.join().unwrap()).sum();
        (base, copied)
    });
    let held = (PEAK.load(Ordering::Relaxed) - base) as usize;
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    (held, copied)
}

/// One build of this tail's copy takes just under half of the budget, so that
/// of handles which come to it together one builds and the others walk on.
#[test]
fn builds_at_one_time_stay_within_the_budget_between_them() {
    for handles in [1, 2, 8] {
        let (held, copied) = rounds(handles);
        println!("{handles} handles: {held} bytes, {copied} copied");
        assert!(copied > 0, "the premise: {handles} handles, none copied");
        assert!(
            held > BUDGET / 4,
            "the premise: {handles} handles held {held}, and no build is in it"
        );
        assert!(held <= BUDGET, "{handles} handles held {held} of {BUDGET}");
    }
}
