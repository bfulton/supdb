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
/// reader that reads every key in a loop. `early`: the flush, whose
/// writes were durable before it, is answered ahead of that fsync, and the
/// next commit and flush answer its failure. A table with a replacing
/// write in it makes a piece the flush has to merge, which waits.
fn a_failed_seal(name: &str, ordered: bool, sync: SyncPolicy, closes_inline: u64, early: bool) {
    let synced = matches!(sync, SyncPolicy::Always);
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
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for n in 0..KEYS {
        let i = if ordered { n } else { (n * 171) % KEYS };
        if early {
            db.append(&key(i), &val(i));
        } else {
            db.put(&key(i), &val(i));
        }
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
        let h = std::sync::Mutex::new(db.reader().unwrap());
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
                if early {
                    let h = h.lock().unwrap();
                    common::wait_for("the look waiting", || h.wake_counts().owed.0 > 0);
                }
                held.fetch_add(1, SeqCst);
            }
        })
    });
    // A look at the segments from another thread, begun before the failure:
    // it waits, and the stop answers it, by its wake and not the wait's
    // clock.
    db.set_wait_floor(std::time::Duration::from_secs(120));
    let told = db.flush();
    let look = db.reader().unwrap();
    let (tx, looked) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(look.levels()));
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
    assert_eq!(told.is_ok(), early, "the flush: {told:?}");
    assert_eq!(db.seal_waits().drains_early, u64::from(early));
    common::wait_for("the failure kept", || db.seals_wedged());
    let at = looked.recv_timeout(std::time::Duration::from_secs(60));
    assert_eq!(at, Ok((0, 0)), "the look over a failed sync");
    db.put(b"after", b"the failure");
    assert!(db.commit().is_err(), "a commit after the failure");
    assert!(db.sync().is_err(), "a sync after the failure");
    assert!(db.flush().is_err(), "a flush after the failure");
    assert!(db.settle().is_err(), "a settle after the failure");
    let bad = wrong(&db.reader().unwrap(), KEYS);
    assert!(bad.is_empty(), "after it: {} wrong, {bad:?}", bad.len());
    assert!(db.close().is_err(), "the close after the failure");
    drop(s);
    let db = Db::open(&d, opts).unwrap();
    // What no sync covered is the policy's to lose.
    if synced {
        let bad = wrong(&db.reader().unwrap(), KEYS);
        assert!(bad.is_empty(), "reopened: {} wrong, {bad:?}", bad.len());
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_table_whose_seal_fails_its_sync_is_read_right() {
    a_failed_seal("lost-seal", false, SyncPolicy::Always, 0, true);
}

/// A table whose flush waits for its seal.
#[test]
fn a_table_whose_piece_fails_its_sync_is_read_right() {
    a_failed_seal("lost-piece", false, SyncPolicy::Always, 0, false);
}

/// The run's close on the writer, whose commits were synced.
#[test]
fn an_ordered_run_whose_sync_fails_is_read_right() {
    a_failed_seal("lost-run", true, SyncPolicy::Always, 1, true);
}

/// The run's close on the seal's thread, which a run owed a sync takes.
#[test]
fn an_ordered_run_closed_on_the_seal_thread_whose_sync_fails_is_read_right() {
    a_failed_seal("lost-run-seal", true, SyncPolicy::EveryN(1000), 0, false);
}

/// The directory's fsync for a seal's names is made beside the segment's
/// own and not after it: the segment's is held until the directory's has
/// answered, which a landing that began its work at the segment's `Ok`
/// would never come to. One device wait and not two, in the three places
/// a seal is closed.
#[test]
fn a_seals_directory_is_synced_beside_its_segment() {
    for (name, ordered, sync, closes_inline) in [
        ("beside-seal", false, SyncPolicy::Always, 0),
        ("beside-run", true, SyncPolicy::Always, 1),
        ("beside-run-seal", true, SyncPolicy::EveryN(1000), 0),
    ] {
        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        let opts = Options {
            sync,
            ..common::files(Options::default())
        };
        let mut db = Db::create(&d, opts).unwrap();
        for n in 0..KEYS {
            let i = if ordered { n } else { (n * 171) % KEYS };
            db.append(&key(i), &val(i));
        }
        db.commit().unwrap();
        let dirs = Arc::new(AtomicU64::new(0));
        let held = Arc::new(AtomicU64::new(0));
        let beside = Arc::new(AtomicBool::new(false));
        // The directory's fsyncs that began with the segment's name in it: one
        // may answer before the segment's own begins.
        let named = Arc::new(AtomicBool::new(false));
        s.after_sync({
            let (dirs, named, d) = (dirs.clone(), named.clone(), d.clone());
            Arc::new(move |_: &str, p: &Path, _, _| {
                if p == d && named.load(SeqCst) {
                    dirs.fetch_add(1, SeqCst);
                }
            })
        });
        s.before_sync({
            let (dirs, held, beside) = (dirs.clone(), held.clone(), beside.clone());
            let (named, d) = (named.clone(), d.clone());
            Arc::new(move |w: &str, p: &Path| {
                if p == d && !common::seg_names(&d).is_empty() {
                    named.store(true, SeqCst);
                }
                // The seal's, the first: a merge the settle runs syncs its
                // outputs with no directory's beside.
                if w == "fsync" && a_segment(p) && held.fetch_add(1, SeqCst) == 0 {
                    // Caught, since a panic cannot leave the layer.
                    let seen = std::panic::catch_unwind(|| {
                        common::wait_for("the directory's fsync", || dirs.load(SeqCst) > 0);
                    });
                    beside.store(seen.is_ok(), SeqCst);
                }
            })
        });
        db.flush().unwrap();
        // By the segment work's own turn, with nobody asking.
        common::wait_for("the seal's landing", || !db.in_flight().0);
        assert!(held.load(SeqCst) > 0, "{name}: premise: the fsync was held");
        assert!(beside.load(SeqCst), "{name}: the directory's fsync waited");
        assert_eq!(db.seal_waits().closes_inline, closes_inline, "{name}");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A look at the store's segments from another thread, parked for the
/// landing an answered flush left owed, and a writer in `settle` or in its
/// next `flush` at the same time: the segment work's own thread makes the
/// landing, so neither waits for the other. The segment's fsync is held
/// until both wait.
#[test]
fn a_look_and_a_writer_both_waiting_for_a_landing_get_it() {
    for (name, again) in [("look-settle", false), ("look-flush", true)] {
        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        // Room for what the held landing keeps, whatever the machine has free.
        let opts = Options {
            memory_budget: Some(common::ROOM),
            ..common::files(Options::default())
        };
        let mut db = Db::create(&d, opts).unwrap();
        for n in 0..KEYS {
            db.append(&key((n * 171) % KEYS), &val((n * 171) % KEYS));
        }
        db.commit().unwrap();
        let (r, look) = (db.reader().unwrap(), db.reader().unwrap());
        let answered = Arc::new(AtomicBool::new(false));
        let both = Arc::new(AtomicBool::new(false));
        // The parks there were before the look and the writer began: read
        // here, since the look may have parked before the hook reads any.
        let from = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let counts = db.reader().unwrap();
        s.before_sync({
            let (answered, both, from) = (answered.clone(), both.clone(), from.clone());
            let (held, r) = (AtomicBool::new(false), std::sync::Mutex::new(r));
            Arc::new(move |w: &str, p: &Path| {
                if w == "fsync" && a_segment(p) && !held.swap(true, SeqCst) {
                    // Caught, since a panic cannot leave the layer.
                    let seen = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let r = r.lock().unwrap();
                        common::wait_for("the flush answered", || answered.load(SeqCst));
                        common::wait_for("the look and the writer waiting", || {
                            let now = r.wake_counts();
                            now.owed.0 > from[0].load(SeqCst) && now.seal.0 > from[1].load(SeqCst)
                        });
                    }));
                    both.store(seen.is_ok(), SeqCst);
                }
            })
        });
        db.flush().unwrap();
        assert_eq!(db.seal_waits().drains_early, 1, "{name}: premise");
        if again {
            db.append(b"zz", b"the next flush's");
            db.commit().unwrap();
        }
        let now = counts.wake_counts();
        from[0].store(now.owed.0, SeqCst);
        from[1].store(now.seal.0, SeqCst);
        drop(counts);
        let looker = std::thread::spawn(move || look.levels());
        answered.store(true, SeqCst);
        if again {
            db.flush().unwrap();
        } else {
            db.settle().unwrap();
        }
        let (parts, _) = looker.join().unwrap();
        // The next flush's segment may have landed before the look was run
        // again.
        let most = 1 + usize::from(again);
        assert!(
            (1..=most).contains(&parts),
            "{name}: the look found the flush's segment: {parts}"
        );
        assert!(both.load(SeqCst), "{name}: both waited");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}
