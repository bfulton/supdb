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
/// write in it makes a piece the flush has to merge, which waits. `copied`:
/// the early flush's segment is published from memory ahead of the fsync
/// (`Options::drain_lands_copied`), and its readers keep that memory.
fn a_failed_seal(
    name: &str,
    ordered: bool,
    sync: SyncPolicy,
    closes_inline: u64,
    early: bool,
    copied: bool,
) {
    let synced = matches!(sync, SyncPolicy::Always);
    let d = scratch(name);
    let s = cutfs::watch(&[&d]);
    s.evict_lost();
    s.fault(Box::new(|w: &str, p: &Path| {
        (w == "fsync" && a_segment(p)).then_some(libc::EIO)
    }));
    let opts = Options {
        sync,
        drain_lands_copied: copied,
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
                if early && copied {
                    // The flush may not have been answered yet, and a look
                    // waits for a landing an answered one left owed.
                    let h = h.lock().unwrap();
                    common::wait_for("the segment published", || h.levels() == (1, 0));
                }
                let from = passes.load(SeqCst);
                common::wait_for("the reader's passes", || {
                    passes.load(SeqCst) >= from.saturating_add(PASSES)
                });
                if early && !copied {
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
    let memory = early && copied;
    let found = Ok((usize::from(memory), 0));
    assert_eq!(at, found, "the look over a failed sync");
    let waits = db.seal_waits();
    assert_eq!(
        (waits.landings_copied, waits.copies_back),
        (memory.into(), 0)
    );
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
    a_failed_seal("lost-seal", false, SyncPolicy::Always, 0, true, false);
    a_failed_seal("lost-seal-copy", false, SyncPolicy::Always, 0, true, true);
}

/// A table whose flush waits for its seal.
#[test]
fn a_table_whose_piece_fails_its_sync_is_read_right() {
    a_failed_seal("lost-piece", false, SyncPolicy::Always, 0, false, true);
}

/// The run's close on the writer, whose commits were synced.
#[test]
fn an_ordered_run_whose_sync_fails_is_read_right() {
    a_failed_seal("lost-run", true, SyncPolicy::Always, 1, true, false);
    a_failed_seal("lost-run-copy", true, SyncPolicy::Always, 1, true, true);
}

/// The run's close on the seal's thread, which a run owed a sync takes.
#[test]
fn an_ordered_run_closed_on_the_seal_thread_whose_sync_fails_is_read_right() {
    a_failed_seal(
        "lost-run-seal",
        true,
        SyncPolicy::EveryN(1000),
        0,
        false,
        true,
    );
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
/// until both wait. Of a segment published behind its syncs: one published
/// from memory leaves no look waiting for them.
#[test]
fn a_look_and_a_writer_both_waiting_for_a_landing_get_it() {
    for (name, again) in [("look-settle", false), ("look-flush", true)] {
        let d = scratch(name);
        let s = cutfs::watch(&[&d]);
        // Room for what the held landing keeps, whatever the machine has free.
        let opts = Options {
            memory_budget: Some(common::ROOM),
            drain_lands_copied: false,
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

/// Whether a sync of `p` is the segment work's of the directory `d` with a
/// segment's name in it, on its own thread or on the names'
/// (`Maint::names_begin`).
fn names_a_segment(d: &Path, p: &Path) -> bool {
    p == d
        && matches!(
            std::thread::current().name(),
            Some("supdb-maint" | "supdb-names")
        )
        && !common::seg_names(d).is_empty()
}

/// What lifts a hold of the layer's, by its drop too: a test that fails with
/// the hold standing lets go of the thread it parked, whose wait would else
/// run out inside the layer, where a panic ends the whole binary.
#[derive(Default)]
struct Go(Arc<AtomicBool>);

impl Go {
    fn lift(&self) {
        self.0.store(true, SeqCst);
    }
}

impl Drop for Go {
    fn drop(&mut self) {
        self.lift();
    }
}

/// The copies standing once the seal's own of the frozen table has gone
/// with the table, which a landing retires and a look behind the last pin
/// frees: what is left is the segments'. Read again behind the count, whose
/// fall comes after the bytes'.
fn segments_copies(copies: &dyn Fn() -> (u64, u64)) -> u64 {
    common::wait_for("the frozen table's copy freed", || copies().1 == 0);
    copies().0
}

/// The reads of one handle that ask for a copy (`COPY_ASKS`).
const ASKS: u64 = 32;

/// `n` point reads by `r`, each right.
fn asks(r: &Reader, n: u64) {
    for i in 0..n {
        let mut got = Vec::new();
        r.read_all(&key(i % KEYS), vf(&mut |v: &[u8]| got.push(v.to_vec())))
            .unwrap();
        assert_eq!(got, [val(i % KEYS)]);
    }
}

/// `a_flush_held`, and the reads made that ask for the segment from memory.
fn a_held_flush(
    d: &Path,
    opts: Options,
    fails: bool,
    ahead: impl FnOnce(&Db),
) -> (cutfs::Session, Db, Go) {
    let held = a_flush_held(d, opts, fails, ahead);
    asks(&held.1.reader().unwrap(), ASKS);
    held
}

/// A store of `KEYS` keys whose flush is answered with its segment's fsync
/// held, and the segment work's of its name. The session, the store and
/// what lifts the hold. `ahead` runs once the writes are committed, ahead of
/// the flush.
fn a_flush_held(
    d: &Path,
    opts: Options,
    fails: bool,
    ahead: impl FnOnce(&Db),
) -> (cutfs::Session, Db, Go) {
    let s = cutfs::watch(&[d]);
    if fails {
        s.evict_lost();
        s.fault(Box::new(|w: &str, p: &Path| {
            (w == "fsync" && a_segment(p)).then_some(libc::EIO)
        }));
    }
    let mut db = Db::create(d, opts).unwrap();
    for n in 0..KEYS {
        db.append(&key((n * 171) % KEYS), &val((n * 171) % KEYS));
    }
    db.commit().unwrap();
    let go = Go::default();
    s.before_sync({
        let (go, d) = (go.0.clone(), d.to_path_buf());
        Arc::new(move |w: &str, p: &Path| {
            if (w == "fsync" && a_segment(p)) || names_a_segment(&d, p) {
                common::wait_for("the hold lifted", || go.load(SeqCst));
            }
        })
    });
    assert!(!db.in_flight().0, "premise: nothing sealed yet");
    ahead(&db);
    db.flush().unwrap();
    assert_eq!(db.seal_waits().drains_early, 1, "premise");
    (s, db, go)
}

/// The mappings of the process that lend a segment's or an ordered index's
/// bytes from its file.
#[cfg(not(supdb_emulated))]
fn mapped(d: &Path) -> usize {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    maps.lines()
        .filter(|l| l.contains(d.to_str().unwrap()))
        .count()
}

/// A scan by `r` begun, and held at its first key until what is returned
/// with its thread is dropped: a pin on the state it began in.
fn a_scan_held(r: Reader) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (end, ended) = std::sync::mpsc::channel::<()>();
    let (at, begun) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        let mut held = |_: &[u8], _: &[u8]| {
            at.send(()).unwrap();
            let _ = ended.recv();
        };
        r.scan(b"", 1, common::kv(&mut held)).unwrap();
    });
    begun.recv().unwrap();
    (end, t)
}

/// The store, a reader and the state a segment was published in, let go in
/// each order around the end of the segment's sync, whether it answers or
/// fails: the copy in memory and the file that waits to take its place go
/// with the segment, and whoever is left reads every key right. Under a
/// stated budget the seal charges its own copy of the table as well, which
/// a scan begun before the flush holds past the landing.
#[test]
fn a_copy_and_its_file_go_with_the_segment_that_holds_them() {
    for (n, fails, budget) in [None, Some(16 << 20)]
        .into_iter()
        .flat_map(|b| [false, true].map(|f| (f, b)))
        .flat_map(|(f, b)| [0, 1, 2].map(|n| (n, f, b)))
    {
        let name = format!("copy-order-{n}-{fails}-{}", budget.is_some());
        let d = scratch(&name);
        let opts = Options {
            memory_budget: budget,
            ..common::files(Options::default())
        };
        let mut scan = None;
        let (s, db, go) = a_held_flush(&d, opts, fails, |db| {
            scan = budget.map(|_| a_scan_held(db.reader().unwrap()));
        });
        let r = db.reader().unwrap();
        assert_eq!(r.levels(), (1, 0), "{name}: published");
        assert_eq!(db.seal_waits().landings_copied, 1, "{name}: from memory");
        assert!(wrong(&r, KEYS).is_empty(), "{name}: from memory");
        // Charged for as long as it stands, and no longer.
        let copies = db.copies_watch();
        if let Some((end, scan)) = scan {
            assert_eq!(copies().1, 1, "{name}: premise: the table's copy held");
            drop(end);
            scan.join().unwrap();
        }
        let files = std::fs::read_dir(&d).unwrap().flatten();
        let len = |e: std::fs::DirEntry| match e.path().extension() {
            Some(x) if x == "sup" || e.file_name().to_string_lossy().contains(".oidx") => {
                e.metadata().unwrap().len()
            }
            _ => 0,
        };
        let files: u64 = files.map(len).sum();
        assert_eq!(segments_copies(&copies), files, "{name}: charged");
        let ended = |db: &Db| {
            common::wait_for("the seal's end", || match fails {
                true => db.seals_wedged(),
                false => db.seal_waits().copies_back == 1 && !db.in_flight().0,
            });
        };
        match n {
            // The reader first, then the sync, then the store.
            0 => {
                drop(r);
                go.lift();
                ended(&db);
                assert!(wrong(&db.reader().unwrap(), KEYS).is_empty(), "{name}");
                drop(db);
            }
            // The store's drop beside the held sync, which it waits out: the
            // reader outlives it.
            1 => {
                let t = std::thread::spawn(move || drop(db));
                for _ in 0..20 {
                    assert!(wrong(&r, KEYS).is_empty(), "{name}: beside the drop");
                }
                go.lift();
                t.join().unwrap();
                assert!(wrong(&r, KEYS).is_empty(), "{name}: past the store");
                drop(r);
            }
            // The state replaced, by a table the next flush would seal, and
            // the reader with it, before the store.
            _ => {
                go.lift();
                ended(&db);
                let mut db = db;
                db.append(b"zz", b"past it");
                assert_eq!(db.commit().is_err(), fails, "{name}");
                assert_eq!(db.flush().is_err(), fails, "{name}");
                if !fails {
                    db.settle().unwrap();
                    let mut got = 0;
                    let one = r.read_all(&key(7), vf(&mut |v: &[u8]| got += v.len()));
                    assert!(one.is_ok() && got == val(7).len(), "{name}");
                } else {
                    assert!(wrong(&r, KEYS).is_empty(), "{name}");
                }
                drop(r);
                drop(db);
            }
        }
        #[cfg(not(supdb_emulated))]
        assert_eq!(mapped(&d), 0, "{name}: nothing of the store left mapped");
        assert_eq!(copies(), (0, 0), "{name}: nothing charged");
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// One key read in a loop, and every key in another, through the moment the
/// files take their copies' places: no byte of it changes and no read fails.
#[test]
fn a_reader_reads_on_as_the_files_take_their_copies_places() {
    let d = scratch("copy-swap");
    let (s, db, go) = a_held_flush(&d, common::files(Options::default()), false, |_| ());
    assert_eq!(db.reader().unwrap().levels(), (1, 0));
    assert_eq!(db.seal_waits().landings_copied, 1, "premise");
    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicU64::new(0));
    let one = {
        let (r, stop, reads) = (db.reader().unwrap(), stop.clone(), reads.clone());
        std::thread::spawn(move || {
            let mut bad = 0u64;
            while !stop.load(SeqCst) {
                let mut same = 0;
                let n = r.read_all(&key(9), vf(&mut |v: &[u8]| same += u64::from(v == val(9))));
                bad += u64::from(n.is_err() || same != 1);
                reads.fetch_add(1, SeqCst);
            }
            bad
        })
    };
    let all = {
        let (r, stop) = (db.reader().unwrap(), stop.clone());
        std::thread::spawn(move || {
            let mut bad = Vec::new();
            while !stop.load(SeqCst) && bad.is_empty() {
                bad = wrong(&r, KEYS);
            }
            bad
        })
    };
    common::wait_for("reads from memory", || reads.load(SeqCst) > 1000);
    go.lift();
    common::wait_for("the files back", || db.seal_waits().copies_back == 1);
    // The reader stands and the memory is given back: it reads the files.
    let copies = db.copies_watch();
    assert_eq!(segments_copies(&copies), 0, "charged past the swap");
    // Its index a moment later, written behind the flush.
    #[cfg(not(supdb_emulated))]
    common::wait_for("the segment and its index, from their files", || {
        mapped(&d) >= 2
    });
    let from = reads.load(SeqCst);
    common::wait_for("reads from the file", || reads.load(SeqCst) > from + 1000);
    stop.store(true, SeqCst);
    assert_eq!(one.join().unwrap(), 0, "reads of the one key gone wrong");
    let bad = all.join().unwrap();
    assert!(bad.is_empty(), "{bad:?}");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush answered from copies, with the store closed or checkpointed ahead
/// of the segment's sync: the segment is lent from its file by the time the
/// indexes owed are written, so its own is, and no open composes it.
#[test]
fn a_segment_lent_from_a_copy_has_its_index_at_the_close_and_a_checkpoint() {
    for by in ["close", "checkpoint"] {
        let (d, c) = (scratch("copy-ords"), common::scratch_name("copy-ords-to"));
        let opts = common::files(Options::default());
        let (s, mut db, go) = a_held_flush(&d, opts.clone(), false, |_| ());
        common::wait_for("the copy", || db.seal_waits().landings_copied == 1);
        assert_eq!(db.seal_waits().copies_back, 0, "premise: lent from it");
        // Its index waits for the file too, however late it is.
        let owed = std::time::Instant::now();
        common::wait_for("an index late", || owed.elapsed().as_millis() > 1200);
        let w = db.seal_waits();
        assert_eq!((w.ords_owed, w.ords_behind), (1, 0), "{by}");
        go.lift();
        let at = match by {
            "close" => {
                db.close().unwrap();
                &d
            }
            _ => {
                db.checkpoint(&c).unwrap();
                drop(db);
                &c
            }
        };
        drop(s);
        let db = Db::open(at, opts).unwrap();
        assert_eq!(db.ord_rebuilt(), 0, "{by}");
        assert!(wrong(&db.reader().unwrap(), KEYS).is_empty(), "{by}");
        drop(db);
        for d in [&d, &c] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// The directory's sync of the segment's name comes behind the publish from
/// memory, and its failure is kept as one of the segment's own is: readers
/// go on over the copies, the next commit answers it, and the open after
/// finds every key.
#[test]
fn a_names_sync_that_fails_behind_the_publish_is_kept() {
    // The slots as they stand, and the logs' names.
    fn kept_beside(d: &Path) -> Vec<(String, Vec<u8>)> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(d).unwrap() {
            let name = e.unwrap().file_name().into_string().unwrap();
            if name.starts_with("manifest") {
                v.push((name.clone(), std::fs::read(d.join(&name)).unwrap()));
            } else if name.starts_with("wal-") {
                v.push((name, Vec::new()));
            }
        }
        v.sort();
        v
    }
    let d = scratch("copy-dir-fails");
    let opts = common::files(Options::default());
    let (s, mut db, go) = a_held_flush(&d, opts.clone(), false, |_| ());
    let r = db.reader().unwrap();
    assert_eq!(r.levels(), (1, 0), "published ahead of both");
    let held = kept_beside(&d);
    assert!(!held.is_empty(), "premise");
    s.fault(Box::new({
        let d = d.clone();
        move |_: &str, p: &Path| names_a_segment(&d, p).then_some(libc::EIO)
    }));
    go.lift();
    common::wait_for("the seal's end", || !db.in_flight().0);
    assert_eq!(db.seal_waits().copies_back, 0, "no file put back");
    assert_eq!(kept_beside(&d), held, "no slot written and no log let go");
    db.append(b"k", b"v");
    assert!(db.commit().is_err(), "the failure is kept");
    assert_eq!(r.levels(), (1, 0));
    assert!(wrong(&r, KEYS).is_empty(), "from memory for good");
    drop(r);
    drop(db);
    drop(s);
    let db = Db::open(&d, opts).unwrap();
    assert!(wrong(&db.reader().unwrap(), KEYS).is_empty(), "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal that ends before its flush has asked is landed whole, and that
/// landing waits for its name's sync before its slot: one that fails is the
/// flush's own answer.
#[test]
fn a_names_sync_is_waited_for_at_the_whole_landing() {
    let d = scratch("copy-dir-whole");
    let opts = common::files(Options::default());
    let s = cutfs::watch(&[&d]);
    s.fault(Box::new({
        let d = d.clone();
        move |_: &str, p: &Path| names_a_segment(&d, p).then_some(libc::EIO)
    }));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for n in 0..KEYS {
        db.append(&key((n * 171) % KEYS), &val((n * 171) % KEYS));
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.hold_drain_ask(true);
    let asker = db.reader().unwrap();
    let ended = std::thread::spawn(move || {
        common::wait_for("the flush held at its ask", || asker.drain_ask_held());
        common::wait_for("the seal's end", || asker.seal_joins_begun() > 0);
        asker.hold_drain_ask(false);
        asker.release_drain_ask();
    });
    assert!(db.flush().is_err(), "the names' sync failed");
    ended.join().unwrap();
    assert!(wrong(&r, KEYS).is_empty());
    drop(r);
    drop(db);
    drop(s);
    let db = Db::open(&d, opts).unwrap();
    assert!(wrong(&db.reader().unwrap(), KEYS).is_empty(), "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The segment work comes to the segment before the flush has asked for its
/// answer, as it does on a device slow to the log's sync, which the flush
/// makes first: the directory's sync of the segment's name is another
/// thread's, or the segment work could answer neither the flush nor a read's
/// ask before the device had answered it.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_names_sync_keeps_neither_a_flush_nor_an_ask_waiting() {
    let d = scratch("copy-ahead");
    let opts = common::files(Options::default());
    let s = cutfs::watch(&[&d]);
    let mut db = Db::create(&d, opts).unwrap();
    for n in 0..KEYS {
        db.append(&key(n * 171 % KEYS), &val(n * 171 % KEYS));
    }
    db.commit().unwrap();
    let go = Go::default();
    s.before_sync({
        let (go, d) = (go.0.clone(), d.to_path_buf());
        Arc::new(move |w: &str, p: &Path| {
            if (w == "fsync" && a_segment(p)) || names_a_segment(&d, p) {
                common::wait_for("the hold lifted", || go.load(SeqCst));
            }
        })
    });
    let r = db.reader().unwrap();
    r.hold_drain_ask(true);
    let opened = std::thread::spawn({
        let d = d.clone();
        move || {
            common::wait_for("the flush held at its ask", || r.drain_ask_held());
            common::wait_for("the segment opened", || mapped(&d) > 0);
            r.hold_drain_ask(false);
            r.release_drain_ask();
        }
    });
    db.flush().unwrap();
    opened.join().unwrap();
    assert_eq!(db.seal_waits().drains_early, 1);
    let r = db.reader().unwrap();
    asks(&r, ASKS);
    assert_eq!(r.levels(), (1, 0), "published ahead of both syncs");
    assert!(db.in_flight().0);
    go.lift();
    common::wait_for("the landing", || !db.in_flight().0);
    assert_eq!(db.seal_waits().copies_back, 1);
    assert!(wrong(&r, KEYS).is_empty());
    drop(r);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Which flushes sync their segment's name apart from the segment work: a
/// table's, answered ahead of it, and not one that closes a run of ordered
/// ingest, whose load would pay for the thread's start.
#[cfg(target_os = "linux")]
#[test]
fn a_tables_flush_syncs_its_names_apart_and_a_runs_does_not() {
    for ordered in [false, true] {
        let d = scratch(&format!("copy-names-run-{ordered}"));
        let s = cutfs::watch(&[&d]);
        let by = Arc::new(std::sync::Mutex::new(Vec::new()));
        s.before_sync({
            let (by, d) = (by.clone(), d.clone());
            Arc::new(move |_: &str, p: &Path| {
                if names_a_segment(&d, p) {
                    let t = std::thread::current();
                    by.lock().unwrap().push(t.name().unwrap().to_string());
                }
            })
        });
        let opts = Options {
            sync: SyncPolicy::Always,
            ..common::files(Options::default())
        };
        let mut db = Db::create(&d, opts).unwrap();
        for n in 0..KEYS {
            let i = if ordered { n } else { (n * 171) % KEYS };
            db.append(&key(i), &val(i));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        common::wait_for("the landing", || !db.in_flight().0);
        assert_eq!(
            db.seal_waits().drains_early,
            1,
            "premise: ordered {ordered}"
        );
        let by_whom = if ordered {
            "supdb-maint"
        } else {
            "supdb-names"
        };
        assert_eq!(by.lock().unwrap()[0], by_whom, "ordered {ordered}");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A power cut at each side of the names' sync and of the segment's, behind
/// a flush answered early whose segment is read from memory, leaves every
/// commit: the log goes on holding them until both have answered.
#[cfg(target_os = "linux")]
#[test]
fn a_cut_beside_a_names_sync_leaves_every_commit() {
    for (tag, names, segment) in [
        ("before-both", false, false),
        ("names-first", true, false),
        ("segment-first", false, true),
        ("behind-both", true, true),
    ] {
        let d = scratch(&format!("copy-cut-{tag}"));
        let opts = Options {
            sync: SyncPolicy::Always,
            ..common::files(Options::default())
        };
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for n in 0..KEYS {
            db.append(&key((n * 171) % KEYS), &val((n * 171) % KEYS));
        }
        db.commit().unwrap();
        let go = Go::default();
        let done = [(); 2].map(|_| Arc::new(AtomicBool::new(false)));
        let which = {
            let d = d.clone();
            move |w: &str, p: &Path| match () {
                _ if names_a_segment(&d, p) => Some(0),
                _ if w == "fsync" && a_segment(p) => Some(1),
                _ => None,
            }
        };
        s.before_sync({
            let (go, which) = (go.0.clone(), which.clone());
            Arc::new(move |w: &str, p: &Path| {
                if which(w, p).is_some_and(|i| ![names, segment][i]) {
                    common::wait_for("the hold lifted", || go.load(SeqCst));
                }
            })
        });
        s.after_sync({
            let done = done.clone();
            Arc::new(move |w: &str, p: &Path, _, _| {
                if let Some(i) = which(w, p) {
                    done[i].store(true, SeqCst);
                }
            })
        });
        db.flush().unwrap();
        let r = db.reader().unwrap();
        if !(names && segment) {
            asks(&r, ASKS);
            assert!(db.in_flight().0, "{tag}: premise: not landed");
        }
        for (i, free) in [names, segment].into_iter().enumerate() {
            if free {
                common::wait_for("the sync let go", || done[i].load(SeqCst));
            } else {
                assert!(!done[i].load(SeqCst), "{tag}: premise: held");
            }
        }
        if names && segment {
            common::wait_for("the landing", || !db.in_flight().0);
        }
        for mode in [
            cutfs::Mode::Drop,
            cutfs::Mode::Tear(1),
            cutfs::Mode::Tear(2),
        ] {
            s.cut_now();
            let laid = scratch(&format!("copy-cut-laid-{tag}"));
            std::fs::create_dir_all(&laid).unwrap();
            s.restore_into(mode, &laid);
            let back = Db::open(&laid, opts.clone()).unwrap();
            let bad = wrong(&back.reader().unwrap(), KEYS);
            assert!(bad.is_empty(), "{tag} {mode:?}: {bad:?}");
            drop(back);
            let _ = std::fs::remove_dir_all(&laid);
        }
        go.lift();
        common::wait_for("the landing", || !db.in_flight().0);
        assert!(wrong(&r, KEYS).is_empty(), "{tag}");
        drop(r);
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store dropped or crashed while its names' sync is on the device ends
/// only once that has ended, its seal's segment failed beside it or not: the
/// directory is another open's from then on.
#[cfg(target_os = "linux")]
#[test]
fn a_store_ends_behind_its_names_sync() {
    for (crash, fails) in [(false, false), (true, false), (false, true), (true, true)] {
        let d = scratch(&format!("copy-ends-{crash}-{fails}"));
        let s = cutfs::watch(&[&d]);
        let opts = common::files(Options::default());
        let mut db = Db::create(&d, opts).unwrap();
        for n in 0..KEYS {
            db.append(&key((n * 171) % KEYS), &val((n * 171) % KEYS));
        }
        db.commit().unwrap();
        let begun = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (ended, ends) = std::sync::mpsc::channel::<()>();
        let ends = std::sync::Mutex::new(ends);
        // On the device until the store has ended, which it may not, or for
        // as long as an end that waits for nothing takes many times over.
        s.before_sync({
            let (begun, done, d) = (begun.clone(), done.clone(), d.clone());
            Arc::new(move |w: &str, p: &Path| {
                if fails && w == "fsync" && a_segment(p) {
                    common::wait_for("the names' sync begun", || begun.load(SeqCst));
                }
                if names_a_segment(&d, p) {
                    begun.store(true, SeqCst);
                    let ended = ends.lock().unwrap();
                    let _ = ended.recv_timeout(std::time::Duration::from_secs(2));
                    done.store(true, SeqCst);
                }
            })
        });
        s.fault(Box::new(move |w: &str, p: &Path| {
            (fails && w == "fsync" && a_segment(p)).then_some(libc::EIO)
        }));
        let _ = db.flush();
        common::wait_for("the names' sync begun", || begun.load(SeqCst));
        if fails {
            common::wait_for("the seal's failure", || db.seals_wedged());
        }
        assert!(!done.load(SeqCst), "premise");
        match crash {
            true => db.crash(),
            false => drop(db),
        }
        assert!(
            done.load(SeqCst),
            "crash {crash}, fails {fails}: ended ahead of its thread"
        );
        drop(ended);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A flush nobody reads after copies nothing, and neither do a look or two:
/// the `ASKS`th read of one handle over the table asks, a point read, a scan
/// or the writer's own, and no other does.
#[test]
fn a_copy_is_made_when_reads_ask_for_it() {
    let linux = u64::from(cfg!(target_os = "linux"));
    for (kind, reads, copied) in [
        ("point", 0, 0),
        ("point", ASKS - 1, 0),
        ("point", ASKS, linux),
        ("scan", ASKS, linux),
        ("writer", ASKS, linux),
        ("two", ASKS - 1, 0),
    ] {
        let tag = format!("{kind}-{reads}");
        let d = scratch(&format!("copy-asked-{tag}"));
        let opts = common::files(Options::default());
        let (s, db, go) = a_flush_held(&d, opts, false, |_| ());
        let r = db.reader().unwrap();
        for _ in 0..reads {
            match kind {
                "scan" => {
                    let none = &mut |_: &[u8], _: &[u8]| ();
                    r.scan(b"", 3, common::kv(none)).unwrap();
                }
                "writer" => asks(&db, 1),
                _ => asks(&r, 1),
            }
        }
        if kind == "two" {
            asks(&db.reader().unwrap(), reads);
        }
        if copied == 1 {
            assert_eq!(r.levels(), (1, 0), "{tag}: a look while held");
            assert!(db.in_flight().0, "{tag}: held still");
        }
        go.lift();
        common::wait_for("the landing", || !db.in_flight().0);
        // An ask behind the syncs is for nothing.
        asks(&r, 2 * ASKS);
        let w = db.seal_waits();
        let found = (w.landings_copied, w.copies_back);
        assert_eq!(found, (copied, copied), "{tag}");
        assert!(wrong(&r, KEYS).is_empty(), "{tag}");
        drop(r);
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Reads that ask once the segment's sync has failed are given no copy of
/// what may be lost: the table answers them.
#[test]
fn an_ask_behind_a_failed_sync_leaves_the_table_answering() {
    let d = scratch("copy-asked-failed");
    let opts = common::files(Options::default());
    let (s, db, go) = a_flush_held(&d, opts, true, |_| ());
    let r = db.reader().unwrap();
    go.lift();
    common::wait_for("the failure kept", || db.seals_wedged());
    asks(&r, 2 * ASKS);
    assert!(wrong(&r, KEYS).is_empty());
    assert_eq!(r.levels(), (0, 0));
    assert_eq!(db.seal_waits().landings_copied, 0);
    drop(r);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A form file is built from its segment's file, and so not of a segment
/// published from memory before that file's sync has answered.
#[test]
fn no_form_is_built_of_a_segment_whose_sync_is_owed() {
    let d = scratch("copy-form");
    let opts = Options {
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        ..common::files(Options::default())
    };
    let (s, db, go) = a_held_flush(&d, opts, false, |_| ());
    let r = db.reader().unwrap();
    assert_eq!(r.levels(), (1, 0));
    // Built in the turn that published it, where it is.
    for _ in 0..PASSES {
        assert!(wrong(&r, KEYS).is_empty());
    }
    let counts = || db.zpage_counts();
    assert_eq!((counts().builds, counts().form_files), (0, 0), "held");
    go.lift();
    common::wait_for("the form", || counts().form_files == 1);
    assert!(wrong(&r, KEYS).is_empty());
    drop(r);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// What an early flush's segment is not published from memory for: files
/// past one `seal_bytes`, a room that does not hold them beside the live
/// table, a store in one file, one under a cipher, and the option off. Each
/// is published behind its sync, and lands.
#[test]
fn a_segment_no_copy_is_taken_of_waits_for_its_sync() {
    let files = || common::files(Options::default());
    let shapes = [
        ("taken", files(), 5392 << 20, 1),
        // As a store that keeps no checksums of its blocks is, and its
        // every value in one.
        (
            "taken-unsummed",
            Options {
                inline_bytes: 0,
                segment: supdb::SegmentOptions {
                    checksums: false,
                    ..Default::default()
                },
                ..files()
            },
            5392 << 20,
            1,
        ),
        ("no-room", files(), 64 << 10, 0),
        (
            "off",
            Options {
                drain_lands_copied: false,
                ..files()
            },
            5392 << 20,
            0,
        ),
        // The segment and its index come to more than the table's values.
        (
            "past-a-seal",
            Options {
                seal_bytes: 48 << 10,
                ..files()
            },
            5392 << 20,
            0,
        ),
    ];
    for (name, opts, left, copied) in shapes {
        // What the others hold leaves the tables room and every reading in
        // reach of the next (`Room::read`).
        let inject = Arc::new(supdb::ZInject::new());
        inject.set_room(8 << 30, 6200 << 20, 0);
        let opts = Options {
            zpages_inject: Some(inject.clone()),
            ..opts
        };
        let d = scratch(&format!("copy-not-{name}"));
        let (s, db, go) = a_held_flush(&d, opts, false, |_| {
            inject.set_room(8 << 30, (8 << 30) - left, 0)
        });
        if copied == 1 {
            assert_eq!(db.reader().unwrap().levels(), (1, 0), "{name}");
        }
        let r = db.reader().unwrap();
        assert!(wrong(&r, KEYS).is_empty(), "{name}: behind the hold");
        go.lift();
        common::wait_for("the landing", || !db.in_flight().0);
        let w = db.seal_waits();
        assert_eq!(
            (w.landings_copied, w.copies_back),
            (copied, copied),
            "{name}"
        );
        assert_eq!(r.levels(), (1, 0), "{name}");
        assert!(wrong(&r, KEYS).is_empty(), "{name}");
        drop(r);
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
    // Nor in a store whose segments are no files of their own, where no read
    // may ask for one: the first is the control.
    let shapes = [
        ("files", files()),
        (
            "one-file",
            Options {
                one_file: true,
                ..Options::default()
            },
        ),
        #[cfg(feature = "cipher")]
        (
            "cipher",
            Options {
                encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
                    common::Gcm::new(&[7; 32]),
                    common::Gcm::new,
                )),
                ..files()
            },
        ),
    ];
    for (name, opts) in shapes {
        let d = scratch(&format!("copy-not-{name}"));
        let s = cutfs::watch(&[&d]);
        let apart = Arc::new(AtomicU64::new(0));
        s.before_sync({
            let apart = apart.clone();
            Arc::new(move |_: &str, _: &Path| {
                let names = std::thread::current().name() == Some("supdb-names");
                apart.fetch_add(u64::from(names), SeqCst);
            })
        });
        let mut db = Db::create(&d, opts).unwrap();
        for n in 0..KEYS {
            db.append(&key((n * 171) % KEYS), &val((n * 171) % KEYS));
        }
        db.commit().unwrap();
        db.hold_seal_sync(true);
        let _release = db.release_seal_after(std::time::Duration::from_secs(30));
        db.flush().unwrap();
        assert_eq!(db.seal_waits().drains_early, 1, "premise: {name}");
        let lends = name == "files" && cfg!(target_os = "linux");
        assert_eq!(db.copy_ask_open(), lends, "{name}");
        db.hold_seal_sync(false);
        common::wait_for("the landing", || !db.in_flight().0);
        assert!(!db.copy_ask_open(), "{name}");
        assert_eq!(db.seal_waits().landings_copied, 0, "{name}");
        assert!(wrong(&db.reader().unwrap(), KEYS).is_empty(), "{name}");
        // The names' sync is a thread's where a read could ask, and the
        // segment work's own everywhere else, the next flush included.
        assert_eq!(apart.load(SeqCst), u64::from(lends), "{name}");
        db.append(&key(0), b"more");
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(apart.load(SeqCst), u64::from(lends), "{name}");
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}
