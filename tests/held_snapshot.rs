//! What a held snapshot keeps: the store as it was taken and nothing that
//! was made and replaced after it, however many rounds of writes pass.
//!
//! A test binary of its own, because it counts every byte the process has
//! allocated; its tests run one at a time (`ALONE`).
#![cfg(target_os = "linux")]

mod common;
use common::{kv, scratch, vf};
use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use supdb::{Db, Isolation, Options, Reader, SyncPolicy};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);

// SAFETY: the system's allocator, with a count beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Relaxed);
        // SAFETY: the caller's own contract, handed on.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        // SAFETY: the caller's own contract, handed on.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n as isize - l.size() as isize, Relaxed);
        // SAFETY: the caller's own contract, handed on.
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

const VLEN: usize = 200;

fn key(i: u32) -> Vec<u8> {
    format!("key-{i:08}").into_bytes()
}

fn value(i: u32, round: u32) -> Vec<u8> {
    let mut v = vec![(i.wrapping_mul(31) + round) as u8; VLEN];
    v[..4].copy_from_slice(&i.to_le_bytes());
    v[4..8].copy_from_slice(&round.to_le_bytes());
    v
}

/// Every key put once, in a scattered order, `batch` to a commit.
fn put_all(db: &mut Db, n: u32, round: u32, batch: u32) {
    for i in 0..n {
        let k = (u64::from(i) * 7919 % u64::from(n)) as u32;
        db.put(&key(k), &value(k, round));
        if i % batch == batch - 1 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
}

/// The bytes the engine holds: the allocator's in use and the engine's
/// own mapped blocks.
fn in_use() -> isize {
    LIVE.load(Relaxed) + Db::mapped_bytes() as isize
}

/// What the census says waits for a pin: the forms and scan snapshots a
/// publish replaced, and the tables and forms of the replaced states.
fn retired(db: &Db) -> u64 {
    const NAMES: [&str; 4] = [
        "retf_copy_cap",
        "rets_copy_cap",
        "snap_retired_cap",
        "mem_retired_cap",
    ];
    let c = db.memory_census();
    NAMES
        .iter()
        .map(|n| {
            // A row of nothing is left out of the census.
            c.iter().find(|(name, _)| name == n).map_or(0, |r| r.1)
        })
        .sum()
}

/// The bytes of the store's files that are unlinked and still mapped, each
/// file once: what stays on the disk for a reader alone.
fn unlinked(dir: &Path) -> u64 {
    let dir = dir.canonicalize().unwrap();
    let mut seen = std::collections::BTreeMap::new();
    for l in std::fs::read_to_string("/proc/self/maps").unwrap().lines() {
        let Some(name) = l.strip_suffix(" (deleted)") else {
            continue;
        };
        if !name.contains(dir.to_str().unwrap()) {
            continue;
        }
        let mut f = name.split_ascii_whitespace();
        let (a, b) = f.next().unwrap().split_once('-').unwrap();
        let at = |s| u64::from_str_radix(s, 16).unwrap();
        let ino = f.nth(3).unwrap().to_string();
        *seen.entry(ino).or_insert(0) += at(b) - at(a);
    }
    seen.values().sum()
}

/// The handle answers every key with round `round`'s value, by a scan and
/// by point reads.
fn sees(r: &Reader, n: u32, round: u32) {
    let mut at = 0;
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            assert_eq!((k, v), (&key(at)[..], &value(at, round)[..]), "key {at}");
            at += 1;
        }),
    )
    .unwrap();
    assert_eq!(at, n, "every key scanned");
    for i in (0..n).step_by(37) {
        let mut got = Vec::new();
        r.read_all(&key(i), vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        assert_eq!(got, [value(i, round)], "key {i}");
    }
}

fn options() -> Options {
    Options {
        sync: SyncPolicy::EveryN(1000),
        ..common::files(common::options())
    }
}

/// Rounds of small commits and scans under one snapshot: what each commit
/// replaces was made after the snapshot, but for the first version of it,
/// so what waits for the snapshot does not grow with the rounds.
#[test]
fn a_held_snapshot_keeps_no_form_made_after_it() {
    let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    const N: u32 = 20_000;
    let raw = i64::from(N) * (VLEN as i64 + 12);
    let dir = scratch("held-snapshot-forms");
    let mut db = Db::create(&dir, options()).unwrap();
    put_all(&mut db, N, 0, 1000);
    db.flush().unwrap();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    r.set_isolation(Isolation::Snapshot);
    let start = in_use();
    let mut held = Vec::new();
    let mut used = Vec::new();
    for round in 1..=6 {
        let mut seen = 0;
        db.scan(b"", usize::MAX, kv(&mut |_, _| seen += 1)).unwrap();
        assert_eq!(seen, N);
        sees(&r, N, 0);
        put_all(&mut db, N, round, 200);
        // At rest: what a landing in progress has replaced waits for the
        // threads that make it.
        db.settle().unwrap();
        held.push(retired(&db) as i64);
        used.push((in_use() - start) as i64);
    }
    sees(&r, N, 0);
    eprintln!("raw {raw}; retired {held:?}; in use past the start {used:?}");
    // The table live at the snapshot, written until its seal, is the
    // snapshot's too, and a table takes two or three times its values.
    assert!(
        held.iter().all(|&b| b <= 8 * raw),
        "what waits for the snapshot, {held:?} bytes over a store of {raw}"
    );
    assert!(
        used.iter().all(|&b| b <= 2 * used[0]),
        "in use past the start, {used:?} bytes over a store of {raw}"
    );
    r.release();
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The store rewritten whole, again and again, under one snapshot: the
/// versions between the snapshot's and the current one are no reader's,
/// and neither the disk nor the memory keeps them.
#[test]
fn a_held_snapshot_keeps_no_version_between_its_own_and_the_current_one() {
    let _one = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    const N: u32 = 20_000;
    let raw = u64::from(N) * (VLEN as u64 + 12);
    let dir = scratch("held-snapshot-versions");
    let mut db = Db::create(&dir, options()).unwrap();
    put_all(&mut db, N, 0, 1000);
    db.flush().unwrap();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    r.set_isolation(Isolation::Snapshot);
    let start = in_use();
    let (mut disk, mut waits, mut used) = (Vec::new(), Vec::new(), Vec::new());
    for round in 1..=10 {
        put_all(&mut db, N, round, 1000);
        db.flush().unwrap();
        db.settle().unwrap();
        disk.push(unlinked(&dir));
        waits.push(retired(&db));
        used.push(in_use() - start);
    }
    sees(&r, N, 0);
    eprintln!("raw {raw}; unlinked {disk:?}; retired {waits:?}; in use past the start {used:?}");
    assert!(disk[0] > raw / 2, "premise: the snapshot holds its version");
    // One version's files, a form file beside its segments where the store
    // keeps one, and no more of them at the last rewrite than at the first.
    assert!(
        disk[0] <= 4 * raw && disk.iter().all(|&b| b <= disk[0] + raw / 2),
        "unlinked and mapped {disk:?} over a store of {raw}"
    );
    assert!(
        waits.iter().all(|&b| b <= 8 * raw),
        "retired {waits:?} over a store of {raw}"
    );
    r.release();
    db.put(&key(0), &value(0, 11));
    db.commit().unwrap();
    db.settle().unwrap();
    assert_eq!(unlinked(&dir), 0, "the release gives the version back");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
