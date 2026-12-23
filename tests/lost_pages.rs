//! What a running store reads once a file's sync has failed and the pages
//! that sync was for have left memory (`cutfs::Session::evict_lost`).
//!
//! The rule: a reader is given bytes from memory, or from a file whose
//! sync has returned `Ok`.
//!
//! The layer binds this binary's writes and syncs, so it is its own.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use supdb::{Db, Options, Reader, SyncPolicy};

mod common;
mod cutfs;

use common::{scratch, vf};

const KEYS: u64 = 400;

/// The reader's passes the segment's fsync is held for before it fails: a
/// segment told of before its sync is published well within them, and one
/// told of after is not, however many there are.
const PASSES: u64 = 300;

fn key(i: u64) -> Vec<u8> {
    format!("k{i:06}").into_bytes()
}

fn val(i: u64) -> Vec<u8> {
    format!("value {i:06} ").repeat(8).into_bytes()
}

/// Every key read by a point read and by a scan, and what was wrong.
fn wrong(r: &Reader, keys: u64) -> Vec<String> {
    let mut bad = Vec::new();
    for i in 0..keys {
        let mut got: Vec<Vec<u8>> = Vec::new();
        match r.read_all(&key(i), vf(&mut |v: &[u8]| got.push(v.to_vec()))) {
            Ok(_) if got == [val(i)] => {}
            a => bad.push(format!("read of {i}: {a:?}, {} values", got.len())),
        }
    }
    let mut at = 0;
    let a = r.scan(
        b"",
        usize::MAX,
        common::kv(&mut |k: &[u8], v: &[u8]| {
            if k != key(at) || v != val(at) {
                bad.push(format!("scan at {at}: {:?}", String::from_utf8_lossy(k)));
            }
            at += 1;
        }),
    );
    if a.is_err() || at != keys {
        bad.push(format!("scan: {a:?}, {at} of {keys} keys"));
    }
    bad
}

/// A segment's file, by its name or its temp name.
fn a_segment(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == "sup" || e == "tmp")
}

/// A seal whose segment's fsync fails, its pages gone at once, beside a
/// reader that reads every key in a loop.
fn a_failed_seal(name: &str, ordered: bool, sync: SyncPolicy, closes_inline: u64) {
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    s.evict_lost();
    s.fault(Box::new(|w: &str, p: &Path| {
        (w == "fsync" && a_segment(p)).then_some(libc::EIO)
    }));
    let opts = Options {
        sync,
        ..common::files(Options::default())
    };
    let mut db = Db::create(&d, opts).unwrap();
    for n in 0..KEYS {
        let i = if ordered { n } else { (n * 171) % KEYS };
        db.put(&key(i), &val(i));
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let passes = Arc::new(AtomicU64::new(0));
    let t = {
        let (stop, passes) = (stop.clone(), passes.clone());
        std::thread::spawn(move || loop {
            let last = stop.load(SeqCst);
            let bad = wrong(&r, KEYS);
            passes.fetch_add(1, SeqCst);
            if last || !bad.is_empty() {
                // No pass comes after this one: the hold ends.
                passes.store(u64::MAX, SeqCst);
                return bad;
            }
        })
    };
    common::wait_for("a pass before the seal", || passes.load(SeqCst) > 0);
    let held = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicBool::new(false));
    s.after_sync({
        let failed = failed.clone();
        Arc::new(move |w: &str, p: &Path, a: Option<i32>, _| {
            if w == "fsync" && a_segment(p) && a.is_some() {
                failed.store(true, SeqCst);
            }
        })
    });
    s.before_sync({
        let (passes, held) = (passes.clone(), held.clone());
        Arc::new(move |w: &str, p: &Path| {
            // The writer's sync of a run's records, beside the close: made
            // between the close's last write and its fsync, it would cover
            // the file whole and leave that fsync nothing to lose.
            if w == "fdatasync" && a_segment(p) {
                common::wait_for("the segment's fsync", || failed.load(SeqCst));
            }
            if w == "fsync" && a_segment(p) {
                let from = passes.load(SeqCst);
                common::wait_for("the reader's passes", || {
                    passes.load(SeqCst) >= from.saturating_add(PASSES)
                });
                held.fetch_add(1, SeqCst);
            }
        })
    });
    let told = db.flush();
    // A flush answered before the fsync has failed, as it is at an early
    // landing, is read past the failure all the same.
    common::wait_for("the pages lost", || s.evicted() > 0);
    stop.store(true, SeqCst);
    let bad = t.join().unwrap();
    assert_eq!(
        db.seal_waits().closes_inline,
        closes_inline,
        "premise: the runs closed on the writer"
    );
    assert!(held.load(SeqCst) > 0, "premise: the fsync was held");
    assert!(
        bad.is_empty(),
        "{} wrong, the first {:?}",
        bad.len(),
        bad[0]
    );
    assert!(told.is_err(), "the flush over a failed fsync answered Ok");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_table_whose_seal_fails_its_sync_is_read_right() {
    a_failed_seal("lost-seal", false, SyncPolicy::Always, 0);
}

/// The run's close on the writer, whose commits were synced.
#[test]
fn an_ordered_run_whose_sync_fails_is_read_right() {
    a_failed_seal("lost-run", true, SyncPolicy::Always, 1);
}

/// The run's close on the seal's thread, which a run owed a sync takes.
#[test]
fn an_ordered_run_closed_on_the_seal_thread_whose_sync_fails_is_read_right() {
    a_failed_seal("lost-run-seal", true, SyncPolicy::EveryN(1000), 0);
}
