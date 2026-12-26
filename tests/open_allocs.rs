//! What an open asks the allocator for, over a store whose files hold a
//! number far past what they can mean: the largest single request, and the
//! most held at once. A binary of its own, since it counts every allocation
//! the process makes; its tests take turns.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use supdb::{Db, KeyCheck, Options};

mod common;

struct Counting;
static LARGEST: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn more(n: usize) {
    LARGEST.fetch_max(n, Relaxed);
    PEAK.fetch_max(LIVE.fetch_add(n, Relaxed) + n, Relaxed);
}

// SAFETY: every call is the system allocator's, with the caller's layout.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        more(l.size());
        // SAFETY: the caller's contract.
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        more(l.size());
        // SAFETY: the caller's contract.
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        // SAFETY: the caller's contract.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_sub(l.size(), Relaxed);
        more(n);
        // SAFETY: the caller's contract.
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `f` answers, the largest single request made while it ran and the
/// most held past what was held at its start.
fn counted<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    let base = LIVE.load(Relaxed);
    LARGEST.store(0, Relaxed);
    PEAK.store(base, Relaxed);
    let r = f();
    (r, LARGEST.load(Relaxed), PEAK.load(Relaxed) - base)
}

const MB: usize = 1 << 20;

/// An ordered index composed again at an open, by either road: missing
/// beside its segment, or without the facts a piece's first read wants. The
/// builder's room is for what the segment holds, one key of 65,535 bytes
/// ahead of thousands of eight included, and not for as many keys of that
/// length, which for a segment of a million keys no machine has.
#[test]
fn an_index_composed_at_an_open_asks_for_no_more_than_its_segment() {
    let _one = alone();
    const KEYS: u64 = 4000;
    let opts = |check| Options {
        direct_ingest: false,
        promote: false,
        flush_schedules: false,
        partition_on_flush: false,
        key_check: check,
        ..common::files(common::options())
    };
    for facts in [false, true] {
        let d = common::scratch("open-allocs-ord");
        let mut db = Db::create(&d, opts(KeyCheck::AtOpen)).unwrap();
        for i in (0..KEYS).rev() {
            db.put(&(i | 1 << 56).to_be_bytes(), b"v");
        }
        db.put(&[0u8; 65_535], b"v");
        db.commit().unwrap();
        db.flush().unwrap();
        db.close().unwrap();
        let ords = |d: &Path| {
            let all = std::fs::read_dir(d).unwrap().flatten().map(|e| e.path());
            all.filter(|p| p.extension().is_some_and(|x| x == "oidx"))
                .collect::<Vec<_>>()
        };
        assert_eq!(ords(&d).len(), 1, "premise: one segment");
        let before = std::fs::read(&ords(&d)[0]).unwrap();
        let check = if facts {
            KeyCheck::AtFirstRead
        } else {
            std::fs::remove_file(&ords(&d)[0]).unwrap();
            KeyCheck::AtOpen
        };
        let (mut db, largest, _) = counted(|| Db::open(&d, opts(check)).unwrap());
        // Its file is written behind the open.
        db.settle().unwrap();
        let what = format!("facts {facts}: the largest request {largest}");
        if facts {
            let now = std::fs::read(&ords(&d)[0]).unwrap();
            assert!(now.len() > before.len(), "premise: the facts were written");
        } else {
            assert_eq!(db.ord_rebuilt(), 1, "premise: {what}");
            assert!(std::fs::read(&ords(&d)[0]).unwrap() == before, "{what}");
        }
        assert!(largest < 16 * MB, "{what}");
        let n = db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
        assert_eq!(n as u64, KEYS + 1, "{what}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

fn crc(seq: u64, body: &[u8]) -> [u8; 4] {
    common::crc32c_from(common::crc32c_from(0, &seq.to_le_bytes()), body).to_le_bytes()
}

/// A slot of `names` names whose fences are 65,535 bytes each, written in
/// twenty-odd bytes a name after the first.
fn long_fences(seq: u64, names: u32) -> Vec<u8> {
    let mut body = 0u64.to_le_bytes().to_vec();
    body.extend_from_slice(&names.to_le_bytes());
    for i in 0..names {
        body.push(1);
        body.extend_from_slice(&u64::from(i).to_le_bytes());
        body.extend_from_slice(&0u64.to_le_bytes());
        for upper in [false, true] {
            if upper {
                body.push(1);
            }
            let shared: u16 = if i == 0 && !upper { 0 } else { u16::MAX };
            body.extend_from_slice(&shared.to_le_bytes());
            body.extend_from_slice(&u32::from(u16::MAX - shared).to_le_bytes());
            body.resize(body.len() + usize::from(u16::MAX - shared), b'k');
        }
    }
    let mut slot = b"SUPDBMAN\x04".to_vec();
    slot.extend_from_slice(&seq.to_le_bytes());
    slot.extend_from_slice(&(body.len() as u32).to_le_bytes());
    slot.extend_from_slice(&crc(seq, &body));
    slot.extend_from_slice(&body);
    slot
}

/// A slot stands for no more than its store: one of a hundred kilobytes
/// whose names, written as what each shares with the last, come to a
/// gigabyte is refused at the first past the room every slot has that is
/// no file; and what stands behind a slot's own bytes is not read.
#[test]
fn a_slot_is_read_and_expanded_no_further_than_its_store() {
    let _one = alone();
    let d = common::scratch("open-allocs-slot");
    let opts = || common::files(common::options());
    let mut db = Db::create(&d, opts()).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    let slots = ["manifest", "manifest.alt"].map(|n| d.join(n));
    let good = slots.clone().map(|p| std::fs::read(p).unwrap());
    let head = &good[0][..9];
    assert_eq!(head, b"SUPDBMAN\x04", "premise: the head this writes");

    let forged = long_fences(1 << 40, 600);
    assert!(forged.len() < 256 << 10, "premise: {}", forged.len());
    for p in &slots {
        std::fs::write(p, &forged).unwrap();
    }
    let (r, _, peak) = counted(|| Db::open(&d, opts()));
    let e = r.err().expect("a forged slot opened").to_string();
    assert!(e.contains("missing from the directory"), "{e:.300}");
    assert!(peak < 64 * MB, "the open held {peak} bytes");

    // Behind each slot, a gigabyte of a sparse file.
    for (p, g) in slots.iter().zip(&good) {
        std::fs::write(p, g).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_len(1 << 30).unwrap();
    }
    let (db, _, peak) = counted(|| Db::open(&d, opts()).unwrap());
    assert_eq!(db.count(b"k").unwrap(), 1);
    assert!(peak < 64 * MB, "the open held {peak} bytes");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of keys that long, whose slot's fences come to more than the
/// room, opens: each name past it is a file, of the directory's or of the
/// one data file's table.
#[test]
fn a_store_of_long_fences_past_the_room_opens() {
    let _one = alone();
    const KEYS: u32 = 150;
    for one_file in [false, true] {
        let d = common::scratch("open-allocs-long");
        let opts = || Options {
            one_file,
            direct_ingest: false,
            partition_bytes: Some(64 << 10),
            seal_bytes: 16 << 20,
            ..common::files(common::options())
        };
        let mut db = Db::create(&d, opts()).unwrap();
        for i in (0..KEYS).rev() {
            let mut k = vec![b'k'; 65_531];
            k.extend_from_slice(&i.to_be_bytes());
            db.put(&k, b"v");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let parts = db.levels().0;
        assert!(parts * 2 * 65_535 > 16 * MB, "premise: {parts} partitions");
        db.close().unwrap();
        let db = Db::open(&d, opts()).unwrap();
        let n = db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
        assert_eq!(n as u32, KEYS, "one file: {one_file}");
        assert_eq!(
            db.levels().0,
            parts,
            "the newest slot, one file: {one_file}"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A one-file store's table that says it lists four million files
/// is refused, having asked for no room for them.
#[test]
fn a_table_of_extents_sizes_no_more_rows_than_its_bytes_hold() {
    let _one = alone();
    let d = common::scratch("open-allocs-table");
    let opts = || Options {
        one_file: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    db.close().unwrap();
    for slot in ["manifest", "manifest.alt"] {
        let p = d.join(slot);
        let mut b = std::fs::read(&p).unwrap();
        let seq = u64::from_le_bytes(b[9..17].try_into().unwrap());
        let at = 25 + u32::from_le_bytes(b[17..21].try_into().unwrap()) as usize;
        let n = u32::from_le_bytes(b[at + 8..at + 12].try_into().unwrap()) as usize;
        // Few enough that a machine which gives the room out still fails.
        b[at + 24..at + 28].copy_from_slice(&(1u32 << 22).to_le_bytes());
        let sum = crc(seq, &b[at + 16..at + 16 + n]);
        b[at + 12..at + 16].copy_from_slice(&sum);
        std::fs::write(&p, b).unwrap();
    }
    let (r, largest, _) = counted(|| Db::open(&d, opts()));
    let e = r.err().expect("a forged table opened").to_string();
    assert!(e.contains("table of extents is torn"), "{e}");
    assert!(largest < 16 * MB, "the largest request: {largest}");
    let _ = std::fs::remove_dir_all(&d);
}
