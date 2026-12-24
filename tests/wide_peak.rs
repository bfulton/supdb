//! What a scan holds in the allocator over a block that has collected far
//! more keys than its records: the tail of a store whose inserts come past
//! its last key, held to a part of the block cache's budget. Its own test
//! binary, as `tests/leak.rs` is, because it counts every allocation.
#![cfg(target_os = "linux")]

mod common;
use common::kv;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use supdb::{Db, Options};

struct Counting;

thread_local! {
    /// The bytes this thread has taken less those it gave back, and the most
    /// of them since `peak` was last asked.
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn add(n: isize) {
    let live = LIVE.get() + n;
    LIVE.set(live);
    PEAK.set(PEAK.get().max(live));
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

/// The most this thread held of the allocator's over `f` past what it held
/// before it: a scan's, whatever the store's own threads do beside it.
fn peak<T>(f: impl FnOnce() -> T) -> (usize, T) {
    let base = LIVE.get();
    PEAK.set(base);
    let t = f();
    ((PEAK.get() - base) as usize, t)
}

const BUDGET: usize = 4 << 20;

fn tail(k: u32) -> Vec<u8> {
    format!("b-{k:08}").into_bytes()
}

/// `[from, to)` of the tail put with a value of `len` bytes each, behind an
/// update of a key in the partition, as the mixes' batches have, so that the
/// inserts past the end go to the hash table and open no direct run.
fn put_tail(db: &mut Db, (from, to): (u32, u32), len: usize) {
    db.put(b"a-00000003", b"base");
    for k in from..to {
        db.put(&tail(k), &vec![k as u8; len]);
    }
    db.commit().unwrap();
}

/// A store of one partition of two hundred keys, under a block cache of
/// `budget`, or of none where that is zero, that settles its forms in its scans.
fn store(name: &str, budget: usize) -> (std::path::PathBuf, Db) {
    let d = common::scratch_name(name);
    let opts = Options {
        seal_bytes: 1 << 28,
        partition_bytes: Some(1 << 30),
        l0_trigger: 1 << 20,
        scan_block_cache: true,
        scan_cache_bytes: budget,
        scan_cache_auto: false,
        commit_forms: false,
        // No seal but the ones the tests ask for: one drops the forms.
        seal_idle: false,
        seal_max_pct: 0,
        seal_room: false,
        forms_settle_backlog_pct: 0,
        // The allocator's, which is what is counted here.
        form_pool: false,
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..200 {
        db.put(format!("a-{k:08}").as_bytes(), b"base");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    (d, db)
}

/// The tail scanned from key `from`, each key held to its value of `len`.
fn scan(db: &Db, from: u32, limit: usize, len: usize) -> usize {
    let mut next = from;
    let mut each = |k: &[u8], v: &[u8]| {
        assert!(k == tail(next) && v.len() == len, "key {next}");
        assert!(v.iter().all(|&b| b == next as u8), "key {next}'s value");
        next += 1;
    };
    let n = db.scan(&tail(from), limit, kv(&mut each)).unwrap();
    assert_eq!(n as u32, next - from);
    n
}

/// A scan over a tail of keys far past what the cache's budget could hold a
/// copy of takes a part of the budget and no more, at the walk that would
/// have bought the copy, at every one after, and with no limit; and answers
/// every key. The tail lies in pieces and in the live table.
#[test]
fn a_tail_past_the_budget_is_walked_and_never_copied_whole() {
    const PIECE: u32 = 15_000;
    const LAST: u32 = 3 * PIECE + 40_000;
    let (d, mut db) = store("wide-peak", BUDGET);
    for p in 0..3 {
        put_tail(&mut db, (p * PIECE, (p + 1) * PIECE), 100);
        db.seal().unwrap();
        db.settle().unwrap();
    }
    put_tail(&mut db, (3 * PIECE, LAST), 100);
    assert_eq!(
        db.levels(),
        (1, 3),
        "the premise: pieces over one partition"
    );
    let scan = |from: u32, limit: usize| scan(&db, from, limit, 100);
    // The snapshot of the unsealed keys, which a scan takes once, first.
    assert_eq!(scan(0, 10), 10);
    assert_eq!(db.block_cache_wide(), 1, "the premise: the tail is wide");
    let walks = db.wide_walks();
    let limit = 3000;
    for i in 0..40 {
        // From among the pieces' keys, and from among the newest, which the
        // live table alone holds.
        let from = match i % 2 {
            0 => i * 1000,
            _ => LAST - limit as u32 - i * 500,
        };
        let (held, n) = peak(|| scan(from, limit));
        assert_eq!(n, limit);
        assert!(held < BUDGET / 2, "scan {i} held {held} of {BUDGET}");
    }
    assert!(db.wide_walks() >= walks + 40, "the tail is walked");
    let (held, n) = peak(|| scan(0, usize::MAX));
    assert_eq!(n as u32, LAST);
    assert!(held < BUDGET / 2, "a whole scan held {held} of {BUDGET}");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A tail whose copy stays well inside a block's part of the budget is
/// copied where the cache has the room its build takes: what the blocks it
/// holds leave, half the budget at the most, and in a cache that has filled
/// a copy's own part. Walked otherwise, a window at a time.
#[test]
fn a_copys_build_takes_what_the_budget_has_free() {
    // Whether the cache holds most of its budget already and the tail lies
    // in a piece, the tail's keys, and whether it is copied.
    for (full, sealed, tail, copied) in [
        (false, false, 4000, true),
        (false, true, 4000, true),
        (true, false, 4000, false),
        (false, false, 8000, false),
        (true, false, 600, true),
    ] {
        let what = format!("full {full}, sealed {sealed}, {tail} keys");
        let (d, mut db) = store("wide-room", BUDGET);
        if full {
            // The partition's blocks copied, over long updates to the keys of
            // every one but the last, which the tail falls in.
            for k in 0..128 {
                db.put(format!("a-{k:08}").as_bytes(), &[7; 32_000]);
            }
            db.commit().unwrap();
            for _ in 0..3 {
                db.scan(b"a-", 200, kv(&mut |_, _| {})).unwrap();
            }
        }
        put_tail(&mut db, (0, tail), 8);
        if sealed {
            db.seal().unwrap();
            db.settle().unwrap();
        }
        // The snapshot of the unsealed keys, which a scan takes once, first.
        scan(&db, 0, 10, 8);
        let before = db.block_cache_bytes();
        assert!(
            full == (before > BUDGET - 392 * 600) && full == (before > BUDGET / 8),
            "{what}: the premise: {before} held"
        );
        let (held, _) = peak(|| {
            for i in 0..100 {
                assert_eq!(scan(&db, i * 3, 200, 8), 200);
            }
        });
        let (_, recopies, _) = db.build_kinds();
        assert_eq!(
            (recopies, db.block_cache_wide()),
            (u64::from(copied), usize::from(!copied)),
            "{what}"
        );
        let part = BUDGET / 8;
        if copied {
            let copy = db.block_cache_bytes() - before;
            assert!(copy < part, "{what}: the copy stays at {copy}");
            assert!((held > part) == (tail == 4000), "{what}: built in {held}");
            // What the build is priced at an entry, the block's records
            // among them (`COPY_ENTRY_PEAK`).
            let priced = 392 * (tail as usize + 200);
            assert!(held <= priced, "{what}: built in {held} of {priced}");
        } else {
            assert!(held < part, "{what}: walked, and held {held}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Values longer than a copy is priced by make no copy past a block's part
/// of the budget either: the build stops at it, and the block is walked.
#[test]
fn a_copy_of_long_values_stops_at_its_part_of_the_budget() {
    let (d, mut db) = store("wide-long", BUDGET);
    put_tail(&mut db, (0, 900), 4000);
    // The snapshot of the unsealed keys, which a scan takes once, first.
    scan(&db, 0, 10, 4000);
    let (held, _) = peak(|| {
        for i in 0..40 {
            assert_eq!(scan(&db, i * 20, 50, 4000), 50);
        }
    });
    let (_, recopies, _) = db.build_kinds();
    assert_eq!(recopies, 1, "the premise: the walks paid for a copy");
    assert_eq!(db.block_cache_wide(), 1, "and the block is walked still");
    assert!(held < BUDGET / 2, "held {held} of {BUDGET}");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A copy bought while the tail was short is patched with the inserts after
/// it until it comes to what a block may take, however little that is, and
/// walked past that; under a budget it is a small part of, it stands.
#[test]
fn a_copy_grown_by_its_tail_is_given_up_at_its_part_of_the_budget() {
    for (budget, stands) in [
        (2 * BUDGET, false),
        (4 * BUDGET, false),
        (32 * BUDGET, true),
    ] {
        let (d, mut db) = store(&format!("wide-grown-{budget}"), budget);
        put_tail(&mut db, (0, 600), 100);
        for i in 0..20 {
            scan(&db, i * 20, 50, 100);
        }
        let (_, recopies, _) = db.build_kinds();
        assert_eq!(recopies, 1, "the premise: a copy was bought");
        assert_eq!(db.block_cache_wide(), 0, "the premise: and stands");
        // Fewer keys than the snapshot is made again at, which makes the
        // tables again with it.
        let mut most = 0;
        for r in 0..39 {
            let from = 600 + r * 100;
            put_tail(&mut db, (from, from + 100), 1500);
            assert_eq!(scan(&db, from, 50, 1500), 50);
            most = most.max(db.block_cache_bytes());
            if r == 5 {
                assert_eq!(db.block_cache_wide(), 0, "patched and not walked");
            }
        }
        assert_eq!(
            db.block_cache_wide(),
            usize::from(!stands),
            "{budget}: walked past its part"
        );
        // The part, and what the blocks and an entry's place take beside
        // the keys and values it bounds.
        let bound = budget / 8 + (256 << 10);
        assert!(most < bound, "{most} of {bound} in one block");
        assert!(
            !stands || most > 5 << 20,
            "the premise: {most} is past any floor"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Without a budget a block's part has no bound, and the walks buy the copy.
#[test]
fn a_cache_without_a_budget_buys_the_copy() {
    let (d, mut db) = store("wide-free", 0);
    put_tail(&mut db, (0, 600), 100);
    for i in 0..20 {
        assert_eq!(scan(&db, i * 20, 50, 100), 50);
    }
    let (_, recopies, _) = db.build_kinds();
    assert_eq!((recopies, db.block_cache_wide()), (1, 0));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
