use super::*;
use std::cell::{Cell, RefCell};

thread_local! {
    static COUNT_OF_PARTITION: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    static EMIT_OF_OLDER: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    static ID_CACHE_SWAP: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    /// Each copy `BuildCtx::copy_from_deltas` made on this thread:
    /// whether it was asked to fit, and the room its buffers hold past
    /// what they hold.
    static DELTA_COPIES: RefCell<Vec<(bool, usize)>> = const { RefCell::new(Vec::new()) };
    #[allow(clippy::type_complexity)]
    static LEND_SEAM: RefCell<Option<Box<dyn FnMut(&Lend, TakeAt)>>> =
        const { RefCell::new(None) };
}

/// `Reader::count_in`'s: past the partition's count of the key, and before
/// the count of any source above it.
pub(super) fn count_of_partition() {
    if let Some(f) = COUNT_OF_PARTITION.with(|c| c.take()) {
        f();
    }
}

/// A count under `Isolation::Dirty` that a put of its key lands inside, past
/// the partition's part of it, is the count of one version of the key: the
/// values it held, or the put's one, never the replaced ones with it. The
/// key has nothing in the live table, or two appends.
#[test]
fn a_dirty_count_a_put_lands_inside_counts_one_version() {
    for (appends, deleted) in [(0u64, false), (2, false), (0, true), (2, true)] {
        let d = std::env::temp_dir().join(format!("supdb-next-count-one-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(&d, Options::default()).unwrap();
        db.append(b"k", b"p1");
        db.append(b"k", b"p2");
        db.append(b"z", b"z");
        db.commit().unwrap();
        db.flush().unwrap();
        if deleted {
            db.delete(b"z");
        }
        db.append(b"other", b"o");
        for _ in 0..appends {
            db.append(b"k", b"a");
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        r.set_isolation(Isolation::Dirty);
        assert_eq!(r.count(b"k").unwrap(), 2 + appends, "the fixture");
        let db = std::rc::Rc::new(RefCell::new(db));
        let inside = db.clone();
        COUNT_OF_PARTITION.with(|c| {
            c.set(Some(Box::new(move || {
                inside.borrow_mut().put(b"k", b"new");
            })))
        });
        let n = r.count(b"k").unwrap();
        assert!(
            COUNT_OF_PARTITION.with(|c| c.take()).is_none(),
            "the put landed inside the count"
        );
        assert_eq!(n, 2 + appends, "{appends} appends, a delete {deleted}");
        assert_eq!(r.count(b"k").unwrap(), 1, "the count after it");
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `BuildCtx::emit_over`'s: past the look at a key's chain in the live
/// table for the oldest source it leaves standing, and before any source's
/// values.
pub(super) fn emit_of_older() {
    if let Some(f) = EMIT_OF_OLDER.with(|c| c.take()) {
        f();
    }
}

/// A scan under `Isolation::Dirty` that a put of a key it is at lands
/// inside, past the look at the key's chain and before its values, hands
/// over one version of the key: what it held, never that and the put's
/// value after it.
#[test]
fn a_dirty_scan_a_put_lands_inside_hands_over_one_version() {
    let d = std::env::temp_dir().join(format!("supdb-next-scan-one-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..200u32 {
        db.append(format!("k{k:03}").as_bytes(), b"p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    r.set_isolation(Isolation::Dirty);
    let scan = |r: &Reader| {
        let mut out: Vec<Vec<u8>> = Vec::new();
        let n = r.scan(b"k100", 1, |k: &[u8], v: &[u8]| {
            assert_eq!(k, b"k100");
            out.push(v.to_vec());
        });
        assert_eq!(n.unwrap(), 1);
        out
    };
    db.append(b"k100", b"a");
    db.commit().unwrap();
    assert_eq!(scan(&r), [b"p".to_vec(), b"a".to_vec()], "the fixture");
    // Past the snapshot's copy of the key's run.
    db.append(b"k100", b"b");
    let db = std::rc::Rc::new(RefCell::new(db));
    let inside = db.clone();
    EMIT_OF_OLDER.with(|c| {
        c.set(Some(Box::new(move || {
            inside.borrow_mut().put(b"k100", b"new");
        })))
    });
    let got = scan(&r);
    assert!(
        EMIT_OF_OLDER.with(|c| c.take()).is_none(),
        "the put landed inside the scan"
    );
    assert_eq!(got, [b"p".to_vec(), b"a".to_vec(), b"b".to_vec()]);
    assert_eq!(scan(&r), [b"new".to_vec()], "the scan after it");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A pass that yields (`Options::upkeep_yields`) and that the writer wants
/// its upkeep back from is cut, and what it leaves of a frozen table's writes
/// is owed with nothing new in the live table's log: the scan after it finds
/// no write to read, and files the rest all the same. The pass is run here,
/// on an understudy, with the ask made before it, over writes read from the
/// log and kept with their table as a freeze's carry keeps them.
#[test]
fn a_cut_pass_leaves_a_frozen_tables_writes_owed_with_nothing_new_to_read() {
    const KEYS: u32 = 2000;
    let d = std::env::temp_dir().join(format!("supdb-next-owed-tail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        upkeep_yields: true,
        scan_cache_ahead: false,
        forms_settle_every: false,
        forms_settle_backlog_pct: 0,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let write = |db: &mut Db, v: &[u8]| {
        for k in 0..KEYS {
            db.append(format!("k{k:05}").as_bytes(), v);
        }
        db.commit().unwrap();
    };
    write(&mut db, b"p");
    db.flush().unwrap();
    db.settle().unwrap();
    db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| ()).unwrap();
    // The commit after a scan files its writes, and the one after it, with
    // no scan between, none.
    write(&mut db, b"a");
    write(&mut db, b"b");
    let to = {
        let _in = db.r.entered();
        assert!(db.r.sync_log(), "the writes read");
        let (fs, st) = (db.r.fs(), db.r.state());
        let read = std::mem::take(&mut *fs.pending.borrow_mut());
        assert_eq!(read.len(), KEYS as usize, "the premise: filed nowhere");
        fs.pending_frozen.borrow_mut().push((st.mem.clone(), read));
        let (log, len, wm) = st.mem.committed_at();
        UpkeepTo {
            gen: st.gen,
            log,
            len,
            wm,
            force: true,
            lent: 0,
            big: 0,
            lives: st.lives,
        }
    };
    let mut thread = db.understudy();
    let fs = db.r.lend_fs().unwrap();
    let word = &db.shared.upkeep.state;
    word.fetch_or(LEND_WANT, AtomicOrdering::AcqRel);
    let (fs, ran, whole) = thread.upkeep_pass(fs, to);
    word.fetch_and(!LEND_WANT, AtomicOrdering::AcqRel);
    assert!(ran && !whole, "the pass ran and was cut: {ran} {whole}");
    let left: usize = fs.pending_frozen.borrow().iter().map(|t| t.1.len()).sum();
    assert_eq!(left, KEYS as usize, "cut before its first step");
    *db.r.fs.0.get_mut() = Some(fs);
    let (mut n, mut bad) = (0, 0);
    let mut got: Vec<u8> = Vec::new();
    db.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
        got.extend_from_slice(v);
        n += 1;
        if n % 3 == 0 {
            bad += usize::from(got != b"pab");
            got.clear();
        }
    })
    .unwrap();
    assert_eq!((n, bad), (3 * KEYS as usize, 0), "values, and keys misread");
    // The live log waits for what is owed, and forms dropped owe nothing.
    let op = db.r.entered();
    let owed = vec![(db.r.state().mem.clone(), Vec::new())];
    db.r.fs().keep_frozen(owed);
    assert_eq!(db.r.fs().yield_step.get(), 0, "a tail is owed");
    db.r.drop_blocks();
    let step = db.r.fs().yield_step.get();
    assert_eq!(step, UPKEEP_YIELD_ENTRIES, "nothing is owed");
    drop(op);
    drop(thread);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit that waits for its writes to be filed waits for no fill
/// (`Lend::tell_filed`): a rollback that made the live table again dropped
/// every form, and with the fill that builds them held, the commit after it
/// comes back, with its writes' forms published at it and read by a handle.
/// The fill let go, the forms are whole again.
#[test]
fn a_paced_commit_waits_for_no_fill_of_the_stores_forms() {
    const KEYS: u32 = 20_000;
    const FILLING: u8 = 32;
    let d = std::env::temp_dir().join(format!("supdb-next-pace-fill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Background(1),
        scan_cache_ahead: false,
        partition_bytes: Some(256 << 10),
        seal_max_pct: 0,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("k{k:05}").into_bytes();
    let write = |db: &mut Db, n: u32, v: u8| {
        for k in 0..n {
            db.put(&key(k * (KEYS / n)), &[v]);
        }
    };
    write(&mut db, KEYS, b'a');
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let h = db.reader().unwrap();
    let count = |h: &Reader, v: u8| {
        let (mut all, mut of) = (0, 0);
        h.scan(b"", usize::MAX, |_: &[u8], x: &[u8]| {
            all += 1;
            of += u32::from(x == [v]);
        })
        .unwrap();
        (all, of)
    };
    // A scan behind every commit, so that a commit expects one next and
    // waits for all of its writes.
    for _ in 0..4 {
        write(&mut db, 100, b'b');
        db.commit().unwrap();
        assert_eq!(count(&h, b'b'), (KEYS, 100));
    }
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(count(&h, b'b'), (KEYS, 100));
    let made = |db: &Db| {
        let c = &db.shared.seal_counts;
        c.tables_remade.load(AtomicOrdering::Relaxed)
    };
    let before = made(&db);
    write(&mut db, 1000, b'x');
    db.rollback().unwrap();
    assert_eq!(made(&db), before + 1, "the premise: every form dropped");

    let shared = db.shared.clone();
    shared
        .upkeep_hold_at
        .fetch_or(FILLING, AtomicOrdering::AcqRel);
    let let_go = {
        let shared = shared.clone();
        move || {
            shared
                .upkeep_hold_at
                .fetch_and(!FILLING, AtomicOrdering::AcqRel)
        }
    };
    let held_back = || shared.upkeep.held_back.load(AtomicOrdering::Relaxed);
    let waited = held_back();
    // The pass held until the commit has come to wait for it.
    db.hold_upkeep_pass(true);
    write(&mut db, 200, b'c');
    let (back, waits) = std::sync::mpsc::channel::<()>();
    let gave_up = std::thread::scope(|s| {
        let (let_go, shared) = (let_go.clone(), &shared);
        let end = s.spawn(move || {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while held_back() == waited && std::time::Instant::now() < end {
                std::thread::yield_now();
            }
            Db::set_hold_bit(&shared.upkeep_hold_at, 1, false);
            let late = waits
                .recv_timeout(std::time::Duration::from_secs(20))
                .is_err();
            if late {
                let_go();
            }
            late
        });
        db.commit().unwrap();
        // Dropped by the other side only where it gave up.
        let _ = back.send(());
        end.join().unwrap()
    });
    assert!(!gave_up, "the commit waited for the fill");
    assert!(
        db.pace_runs.hold_pays(),
        "the premise: all of it waited for"
    );
    assert_eq!(held_back(), waited + 1, "the premise: the commit waited");
    let t = std::time::Instant::now();
    // Told of the filing with the fill held, and not let go by the wait's own
    // end (`PACE_WAIT_MOST`).
    while !shared.upkeep_holding.load(AtomicOrdering::Acquire) || db.upkeep_behind() > 0 {
        assert!(
            t.elapsed().as_secs() < 60,
            "no word of the filing ahead of a fill"
        );
        std::thread::yield_now();
    }
    {
        let _in = h.entered();
        let st = h.state();
        assert_eq!(
            st.forms_at.load(AtomicOrdering::Acquire),
            st.mem.committed_log(),
            "the forms published at the commit"
        );
        assert!(!st.forms_complete.load(AtomicOrdering::Acquire));
    }
    assert_eq!(count(&h, b'c'), (KEYS, 200));
    let_go();
    db.settle().unwrap();
    assert!(db.r.fs().tables_complete.get(), "the fill made");
    assert_eq!(count(&h, b'c'), (KEYS, 200));
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A paced store of `KEYS` keys, a scan behind every commit so that a commit
/// waits for all of its writes, and its handle; `every` as the option is.
fn paced(name: &str, keys: u32, level: u8, every: bool) -> (std::path::PathBuf, Db, Reader) {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Background(level),
        scan_cache_ahead: false,
        seal_max_pct: 0,
        forms_settle_every: every,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    paced_batch(&mut db, keys, keys, 0, b'a');
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let h = db.reader().unwrap();
    for _ in 0..4 {
        paced_batch(&mut db, keys, 100, 0, b'b');
        db.commit().unwrap();
        assert_eq!(whole_count(&h, b'b'), (keys, 100));
    }
    (d, db, h)
}

/// `n` of `keys` keys put, spread over the store from `from`.
fn paced_batch(db: &mut Db, keys: u32, n: u32, from: u32, v: u8) {
    for k in 0..n {
        db.put(format!("k{:05}", k * (keys / n) + from).as_bytes(), &[v]);
    }
}

/// The keys a handle's scan of the whole meets, and those that read `v`.
fn whole_count(h: &Reader, v: u8) -> (u32, u32) {
    let (mut all, mut of) = (0, 0);
    h.scan(b"", usize::MAX, |_: &[u8], x: &[u8]| {
        all += 1;
        of += u32::from(x == [v]);
    })
    .unwrap();
    (all, of)
}

/// A fill under way stops at its next block for a commit that waits
/// (`Reader::fill_left`), and is owed: held at a block, with a commit come to
/// wait behind it and let go, it builds none of the forms left before the
/// commit is back, and the passes after it build them all.
#[test]
fn a_fill_stops_at_a_block_for_a_commit_that_waits() {
    const KEYS: u32 = 20_000;
    const FILLING: u8 = 32;
    const AT_A_BLOCK: u8 = 64;
    let (d, mut db, h) = paced("fill-stops", KEYS, 1, false);
    // Nothing in the live table, so that the first pass's batch is small.
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(whole_count(&h, b'b'), (KEYS, 100));
    let made = |db: &Db| {
        let c = &db.shared.seal_counts;
        c.tables_remade.load(AtomicOrdering::Relaxed)
    };
    let before = made(&db);
    paced_batch(&mut db, KEYS, 4000, 1, b'x');
    for k in 0..4000u32 {
        db.put(format!("new{k:05}").as_bytes(), b"x");
    }
    db.rollback().unwrap();
    assert_eq!(made(&db), before + 1, "the premise: every form dropped");

    let shared = db.shared.clone();
    let hold = |bit: u8| shared.upkeep_hold_at.fetch_or(bit, AtomicOrdering::AcqRel);
    let built = || shared.forms_events[6].load(AtomicOrdering::Relaxed);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    hold(AT_A_BLOCK);
    paced_batch(&mut db, KEYS, 100, 3, b'c');
    db.commit().unwrap();
    while !shared.upkeep_holding.load(AtomicOrdering::Acquire) {
        assert!(std::time::Instant::now() < end, "the pass came to no fill");
        std::thread::yield_now();
    }
    // The fill of the pass after it is held before it begins.
    hold(FILLING);
    let at = built();
    // With no scan since the commit before and fewer writes than wake the
    // thread or come to the backlog's bound, the pass that files these is due
    // by the fill it is left alone.
    // Two commits, since with no scan between them the thread may trail by
    // one. Of other blocks than the first's, whose own pass builds those it
    // filed.
    let owed = shared.fill_owed_due.load(AtomicOrdering::Relaxed);
    paced_batch(&mut db, KEYS, 80, 104, b'c');
    db.commit().unwrap();
    paced_batch(&mut db, KEYS, 80, 154, b'c');
    // However long the watcher and the thread take to come to it.
    db.pace_waits_on();
    let waited = std::thread::scope(|s| {
        let shared = &shared;
        let seen = s.spawn(move || {
            let waits = || shared.upkeep.paced.load(AtomicOrdering::Acquire) != 0;
            while !waits() && std::time::Instant::now() < end {
                std::thread::yield_now();
            }
            let seen = waits();
            shared
                .upkeep_hold_at
                .fetch_and(!AT_A_BLOCK, AtomicOrdering::AcqRel);
            seen
        });
        db.commit().unwrap();
        seen.join().unwrap()
    });
    assert!(waited, "the premise: the commit waited");
    assert_eq!(built() - at, 0, "forms built before a commit that waited");
    shared.upkeep_hold_at.store(0, AtomicOrdering::Release);
    db.settle().unwrap();
    assert!(db.r.fs().tables_complete.get(), "the fill made");
    assert!(built() - at > 20, "the premise: forms were left");
    assert_eq!(
        shared.fill_owed_due.load(AtomicOrdering::Relaxed),
        owed + 1,
        "the premise: due by nothing else"
    );
    assert_eq!(whole_count(&h, b'c'), (KEYS, 260));
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A fill stops for no commit whose writes its pass has filed
/// (`Reader::commit_waits`): with the commit told and not yet gone on, the
/// pass that told it builds every form, no commit after it to make another.
#[test]
fn a_fill_stops_for_no_commit_that_was_told() {
    const KEYS: u32 = 20_000;
    let (d, mut db, h) = paced("fill-told", KEYS, 1, true);
    paced_batch(&mut db, KEYS, 4000, 1, b'x');
    for k in 0..4000u32 {
        db.put(format!("new{k:05}").as_bytes(), b"x");
    }
    db.rollback().unwrap();
    let shared = db.shared.clone();
    let left = shared.fill_deferred.load(AtomicOrdering::Relaxed);
    paced_batch(&mut db, KEYS, 100, 3, b'c');
    // The pass held until the commit has come to wait for it.
    db.hold_upkeep_pass(true);
    let let_go = {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while shared.upkeep.paced.load(AtomicOrdering::Acquire) == 0
                && std::time::Instant::now() < end
            {
                std::thread::yield_now();
            }
            Db::set_hold_bit(&shared.upkeep_hold_at, 1, false);
        })
    };
    let told = std::rc::Rc::new(Cell::new(false));
    let saw = told.clone();
    with_lend_seam(
        move |lend, at| {
            if at == TakeAt::Paced {
                let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while !lend.caught_up() && std::time::Instant::now() < end {
                    std::thread::yield_now();
                }
                saw.set(lend.caught_up() && lend.paced.load(AtomicOrdering::Relaxed) != 0);
            }
        },
        || db.commit().unwrap(),
    );
    let_go.join().unwrap();
    assert!(told.get(), "the premise: waited, and held past the pass");
    db.settle().unwrap();
    assert!(db.r.fs().tables_complete.get(), "the fill made");
    assert_eq!(shared.fill_deferred.load(AtomicOrdering::Relaxed), left);
    assert_eq!(whole_count(&h, b'c'), (KEYS, 100));
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit that waits for a pass to its end waits for its fill too, which
/// does not stop for it (`Lend::paced`): stopped for every such commit it
/// was never made.
#[test]
fn a_fill_stops_for_no_commit_that_waits_for_the_whole_pass() {
    const KEYS: u32 = 20_000;
    let (d, mut db, h) = paced("fill-whole", KEYS, 3, true);
    let made = |db: &Db| {
        let c = &db.shared.seal_counts;
        c.tables_remade.load(AtomicOrdering::Relaxed)
    };
    let before = made(&db);
    paced_batch(&mut db, KEYS, 4000, 1, b'x');
    for k in 0..4000u32 {
        db.put(format!("new{k:05}").as_bytes(), b"x");
    }
    db.rollback().unwrap();
    assert_eq!(made(&db), before + 1, "the premise: every form dropped");
    let shared = db.shared.clone();
    let built = || shared.forms_events[6].load(AtomicOrdering::Relaxed);
    let (at, left) = (built(), shared.fill_deferred.load(AtomicOrdering::Relaxed));
    // The fill held until the commit it is behind waits again, told that its
    // writes are filed.
    const FILLING: u8 = 32;
    shared
        .upkeep_hold_at
        .fetch_or(FILLING, AtomicOrdering::AcqRel);
    paced_batch(&mut db, KEYS, 100, 3, b'c');
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let waited = std::thread::scope(|s| {
        let shared = &shared;
        let seen = s.spawn(move || {
            let waits = || {
                shared.upkeep_holding.load(AtomicOrdering::Acquire)
                    && !shared.upkeep.waiter.load(AtomicOrdering::Acquire).is_null()
            };
            while !waits() && std::time::Instant::now() < end {
                std::thread::yield_now();
            }
            let seen = waits();
            shared
                .upkeep_hold_at
                .fetch_and(!FILLING, AtomicOrdering::AcqRel);
            seen
        });
        db.commit().unwrap();
        seen.join().unwrap()
    });
    assert!(waited, "the premise: the commit waited for the fill");
    assert!(built() - at > 20, "forms built behind the commits");
    assert_eq!(shared.fill_deferred.load(AtomicOrdering::Relaxed), left);
    assert_eq!(whole_count(&h, b'c'), (KEYS, 100));
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit held to the pace goes on after `PACE_WAIT_MOST` with the thread
/// no nearer, until the thread trails by `PACE_SHARES` of what the commit is
/// held to: the one past that waits for the thread. Nothing the thread has
/// not filed is lost to a read.
#[test]
fn a_paced_commits_wait_has_an_end_until_the_backlog_has_none() {
    const KEYS: u32 = 20_000;
    let (d, mut db, h) = paced("pace-end", KEYS, 1, true);
    db.hold_upkeep_pass(true);
    let held = db.shared.upkeep.held_back.load(AtomicOrdering::Relaxed);
    let shared = db.shared.clone();
    // The share a syncing batch is held to, and more than any batch here.
    let share = u64::from(KEYS) * db.opts.upkeep_pace_syncs_bp as u64 / 10_000;
    let batch = 25;
    // A wait with no end is given one, past which the test fails.
    let (over, last) = (shared.clone(), std::time::Duration::from_millis(500));
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(30));
        Db::set_hold_bit(&over.upkeep_hold_at, 1, false);
    });
    assert!(share > u64::from(batch), "the premise: {share}");
    let within = (share * PACE_SHARES / u64::from(batch)) as u32;
    for i in 0..within {
        let t = std::time::Instant::now();
        paced_batch(&mut db, KEYS, batch, 1 + i, b'c');
        db.commit().unwrap();
        // A pass that waits at the hold is woken to nothing.
        assert!(
            t.elapsed().as_secs() < 20,
            "commit {i} waited for the thread"
        );
        assert_eq!(
            shared.upkeep.paced.load(AtomicOrdering::Relaxed),
            0,
            "a fill stops for a commit that went on"
        );
    }
    let waited = shared.upkeep.held_back.load(AtomicOrdering::Relaxed) - held;
    assert!(waited > 0, "the premise: they waited");
    let from = std::time::Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(last);
            Db::set_hold_bit(&shared.upkeep_hold_at, 1, false);
        });
        paced_batch(&mut db, KEYS, batch, 1 + within, b'c');
        db.commit().unwrap();
        assert!(from.elapsed() >= last, "past the most, and it went on");
    });
    assert_eq!(whole_count(&h, b'c'), (KEYS, batch * (within + 1)));
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The commits of a writer that never pauses are held for no more in all than
/// the pace may hold it (`PaceLeft`): with the thread at a stand they go on
/// from there, further past the thread than any commit waits for it otherwise.
/// Once all of that time is back a commit waits again, where the thread is
/// near.
#[test]
fn a_writer_that_never_pauses_is_held_for_a_part_of_the_time() {
    const KEYS: u32 = 20_000;
    let (d, mut db, h) = paced("pace-part", KEYS, 1, true);
    db.hold_upkeep_pass(true);
    let shared = db.shared.clone();
    let share = u64::from(KEYS) * db.opts.upkeep_pace_syncs_bp as u64 / 10_000;
    let batch = 200;
    assert!(share < u64::from(batch), "the premise: {share}");
    // A wait with no end is given one, past which the test fails.
    let over = shared.clone();
    let (ends, ended) = std::sync::mpsc::channel::<()>();
    let end = std::thread::spawn(move || {
        let _ = ended.recv_timeout(std::time::Duration::from_secs(30));
        Db::set_hold_bit(&over.upkeep_hold_at, 1, false);
    });
    let t = std::time::Instant::now();
    let mut commits = 0;
    while !db.pace_left.spent {
        paced_batch(&mut db, KEYS, batch, commits % 100, b'c');
        db.commit().unwrap();
        commits += 1;
        assert!(t.elapsed().as_secs() < 20, "commit {commits} waited");
    }
    assert!(t.elapsed() >= PACE_HELD_MOST, "the premise: they waited");
    let held = || shared.upkeep.held_back.load(AtomicOrdering::Relaxed);
    let past = u64::from(batch) * PACE_SHARES;
    let at = held();
    while db.upkeep_behind() <= past {
        paced_batch(&mut db, KEYS, batch, commits % 100, b'c');
        db.commit().unwrap();
        commits += 1;
        // Time let by here gives none of it back.
        db.pace_left.held(PACE_HELD_MOST);
    }
    assert_eq!(held(), at, "a commit waited with none of the time left");
    // All of it back, with the thread still where it stood.
    let ago = std::time::Instant::now().checked_sub(PACE_HELD_MOST * (PACE_HELD_PART + 1));
    db.pace_left
        .since(ago.expect("a clock that has run a while"));
    paced_batch(&mut db, KEYS, batch, 0, b'c');
    db.commit().unwrap();
    assert_eq!(held(), at, "a commit waited for a thread far behind");
    // And with the thread near.
    Db::set_hold_bit(&shared.upkeep_hold_at, 1, false);
    db.settle().unwrap();
    db.hold_upkeep_pass(true);
    // One batch may stand unfiled, and two may not.
    for i in 0..2 {
        paced_batch(&mut db, KEYS, batch, i, b'd');
        db.commit().unwrap();
    }
    assert!(held() > at, "no commit waits again");
    db.hold_upkeep_pass(false);
    assert_eq!(whole_count(&h, b'd'), (KEYS, 2 * batch));
    drop(ends);
    end.join().unwrap();
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A small batch with a scan before it is lent where the thread has an earlier
/// one still to file (`Db::hand_over_upkeep`): settled at the commit, it would
/// wait for the pass in flight and settle all that the thread was lent.
#[test]
fn a_small_batch_waits_for_no_pass_in_flight() {
    const KEYS: u32 = 20_000;
    let (d, db, h) = paced("small-lent", KEYS, 1, false);
    drop(h);
    drop(db);
    let opts = Options {
        upkeep: Upkeep::Background(1),
        sync: SyncPolicy::Explicit,
        seal_max_pct: 0,
        ..Options::default()
    };
    let mut db = Db::open(&d, opts).unwrap();
    let h = db.reader().unwrap();
    let shared = db.shared.clone();
    let count = |c: &std::sync::atomic::AtomicU64| c.load(AtomicOrdering::Relaxed);
    // With the thread caught up it is settled here, once the scans have the
    // store's forms made.
    let small = |db: &mut Db, v| {
        const { assert!(100 < UPKEEP_WAKE_WRITES, "the premise: a small batch") };
        let at = count(&shared.settle_gathered);
        paced_batch(db, KEYS, 100, 0, v);
        db.commit().unwrap();
        count(&shared.settle_gathered) - at
    };
    let mut here = 0;
    for _ in 0..8 {
        whole_count(&h, b'c');
        db.settle().unwrap();
        here = small(&mut db, b'c');
    }
    assert_eq!(here, 100, "a small batch is settled here");
    // Behind: a burst's batch in the thread's hands, its pass held.
    db.hold_upkeep_pass(true);
    let began = count(&shared.upkeep.begun);
    paced_batch(&mut db, KEYS, 2_000, 0, b'd');
    db.commit().unwrap();
    shared.upkeep.wake();
    crate::bytes::wait_for("the pass is in flight", || {
        count(&shared.upkeep.begun) > began
    });
    // A wait with no end is given one, past which the test fails.
    let over = shared.clone();
    let (ends, ended) = std::sync::mpsc::channel::<()>();
    let end = std::thread::spawn(move || {
        let _ = ended.recv_timeout(std::time::Duration::from_secs(20));
        Db::set_hold_bit(&over.upkeep_hold_at, 1, false);
    });
    assert_eq!(whole_count(&h, b'd'), (KEYS, 2_000));
    let takes = count(&shared.upkeep.takes);
    assert_eq!(
        small(&mut db, b'e'),
        0,
        "a commit settled the thread's batch"
    );
    assert_eq!(
        count(&shared.upkeep.takes),
        takes,
        "it took the upkeep back"
    );
    drop(ends);
    end.join().unwrap();
    db.settle().unwrap();
    assert_eq!(whole_count(&h, b'e'), (KEYS, 100));
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The bounds a landing leaves (`TableBounds::keep_last`): the last bases',
/// at the front and none past them, and nothing to keep where the snapshot
/// has more bases than were walked.
#[test]
fn a_landing_moves_the_bases_bounds_it_keeps_to_the_front() {
    let run = |n: u32| {
        std::sync::Arc::new(SnapBounds {
            at: vec![0, n],
            cuts: Box::new([]),
            ready: Box::new([]),
        })
    };
    let of = |ns: &[u32]| {
        let mut bases: [Option<std::sync::Arc<SnapBounds>>; MAX_FROZEN] = Default::default();
        for (b, &n) in bases.iter_mut().zip(ns) {
            *b = Some(run(n));
        }
        TableBounds {
            live: run(0),
            bases,
        }
    };
    let left = |t: &TableBounds| -> Vec<Option<usize>> {
        t.bases
            .iter()
            .map(|b| b.as_ref().map(|b| b.over(0)))
            .collect()
    };
    let mut t = of(&[1, 2]);
    assert!(t.keep_last(1));
    let mut want = vec![None; MAX_FROZEN];
    want[0] = Some(2);
    assert_eq!(left(&t), want);
    assert!(!t.keep_last(2), "a snapshot of more bases");
    assert!(t.keep_last(0));
    assert_eq!(left(&t), vec![None; MAX_FROZEN]);
}

/// The bounds of a source against a partition whose keys are in two groups
/// of one head each are found in a walk of the source and a step or two a
/// boundary, and are the ones every boundary's record gives.
#[test]
fn bounds_by_heads_walk_a_group_of_one_head_once() {
    const GROUP: usize = 16_000;
    let d = std::env::temp_dir().join(format!("supdb-next-one-head-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(&d, Options::default()).unwrap();
    let key = |g: &str, i: usize| format!("{g}/orders/{i:012}").into_bytes();
    let keys = |step: usize| -> Vec<Vec<u8>> {
        ["a", "b"]
            .iter()
            .flat_map(|g| (0..GROUP).step_by(step).map(move |i| key(g, i)))
            .collect()
    };
    for k in keys(1) {
        db.put(&k, b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let steps = std::cell::Cell::new(0);
    let _in = db.r.entered();
    let seg = &db.r.segs()[0];
    let counts = &db.shared.asks;
    let bounds = |source: &[Vec<u8>], by_heads: bool| {
        steps.set(0);
        block_bounds_of(
            seg,
            seg.blocks(),
            source.len(),
            (by_heads, counts),
            |k| source.partition_point(|s| s.as_slice() < k),
            |from, end, bound| {
                let mut i = from;
                while i < end.min(source.len()) {
                    steps.set(steps.get() + 1);
                    if source[i].as_slice() >= bound {
                        break;
                    }
                    i += 1;
                }
                i
            },
            |r, out| db.r.cache_key_at(seg, r, out),
        )
        .unwrap()
    };
    assert_eq!(seg.blob.keys(), 2 * GROUP, "the premise: one partition");
    let (mut lo, mut hi) = (Vec::new(), Vec::new());
    assert!(
        seg.ord.whole_key_at(CACHE_BLOCK, &mut lo).is_none()
            && seg.ord.head_bracket(CACHE_BLOCK, &mut lo, &mut hi),
        "the premise: a head that is not the key"
    );
    // A source of both groups, and one that ends with the first.
    let both = keys(7);
    for source in [&both[..], &both[..both.len() / 2]] {
        let by_records = bounds(source, false);
        assert_eq!(bounds(source, true), by_records);
        let most = source.len() + 3 * seg.blocks();
        assert!(steps.get() <= most, "{} steps, past {most}", steps.get());
    }
    drop(_in);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle that holds its part of the block cache is given room for a block
/// at one ask in `SHARE_TURNS`, a walk's asks counted with a build's, and the
/// build that takes a walk's room is let through and no build after it. One
/// whose part is under a few blocks is given none, and asks for the sum over
/// the handles as seldom.
#[test]
fn a_walks_room_is_its_builds_and_comes_one_turn_in_so_many() {
    const BUDGET: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-turns-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        scan_cache_bytes: BUDGET,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..1000 {
        db.put(format!("k{k:05}").as_bytes(), b"value");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let (other, h) = (db.reader().unwrap(), db.reader().unwrap());
    let _in = h.entered();
    let turns = || h.fs().short_turns.get();
    // Its part held, and the other's.
    other.set_cache_bytes(BUDGET / 2);
    h.set_cache_bytes(BUDGET / 2);
    for round in 0..3 {
        for turn in 1..SHARE_TURNS {
            assert!(!h.room_now(), "round {round}: a walk at turn {turn}");
        }
        assert!(h.room_now(), "round {round}: the walk whose turn it is");
        assert!(!h.no_room(), "round {round}: the build that walk asked for");
        assert_eq!(turns(), 0, "round {round}: the turns begin again");
    }
    for turn in 1..SHARE_TURNS {
        assert!(h.no_room(), "a build at turn {turn}");
    }
    assert!(!h.no_room(), "the build whose turn it is");
    // Two handles over the whole of it twice, and a part of nothing.
    other.set_cache_bytes(2 * BUDGET);
    for round in 0..3 {
        for _ in 0..SHARE_TURNS {
            assert!(!h.room_now(), "round {round}: no part, no room");
        }
        assert_eq!(turns(), 0, "round {round}: the turns begin again");
    }
    drop(_in);
    drop((h, other, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A visit to a block refused room is one turn of the handle's, the build
/// that was refused and the walk after it together.
#[test]
fn a_refused_build_and_its_walk_are_one_turn() {
    const BUDGET: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-one-turn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        commit_forms: false,
        scan_cache_bytes: BUDGET,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..1000 {
        db.put(format!("k{k:05}").as_bytes(), b"value");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let (other, h) = (db.reader().unwrap(), db.reader().unwrap());
    // Its tables made first, which a first scan counts from nothing.
    assert_eq!(h.scan(b"k00900", 3, |_, _| {}).unwrap(), 3);
    db.put(b"k00001", b"above the partition");
    db.commit().unwrap();
    // Its part held, and the other's.
    other.set_cache_bytes(BUDGET / 2);
    h.set_cache_bytes(BUDGET / 2);
    for visit in 1..SHARE_TURNS {
        assert_eq!(h.scan(b"k00000", 3, |_, _| {}).unwrap(), 3);
        assert_eq!(h.block_cache_wide(), 1, "visit {visit}: walked");
        assert_eq!(h.fs().short_turns.get(), visit, "visit {visit}");
    }
    assert_eq!(h.scan(b"k00000", 3, |_, _| {}).unwrap(), 3);
    assert_eq!(h.block_cache_wide(), 0, "built at the turn it is given");
    drop((h, other, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// The builds of wide blocks' copies in progress are held to half of the
/// budget between every handle of the store: one that would pass it is
/// refused, takes nothing, and its walks' rent buys the copy at the first
/// walk after there is room. The room is given back where the build ends,
/// where it makes no copy and where it panics.
#[test]
fn builds_in_progress_share_half_of_the_budget() {
    const BUDGET: usize = 4 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-building-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        commit_forms: false,
        scan_cache_bytes: BUDGET,
        partition_bytes: Some(1 << 30),
        seal_bytes: 1 << 28,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..200 {
        db.put(format!("a{k:05}").as_bytes(), b"value");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let tail = |db: &mut Db, name: &str, n: usize, len: usize| {
        // An update first: a batch of inserts alone would open a run.
        db.put(b"a00003", b"value");
        for k in 0..n {
            db.put(format!("{name}{k:05}").as_bytes(), &vec![b'x'; len]);
        }
        db.commit().unwrap();
    };
    tail(&mut db, "b", 2000, 8);
    let (a, b) = (db.reader().unwrap(), db.reader().unwrap());
    let building = |db: &Db| db.shared.copies_building.load(AtomicOrdering::Relaxed);
    let walks = |h: &Reader| {
        for _ in 0..5 {
            assert_eq!(h.scan(b"b", 1000, |_, _| {}).unwrap(), 1000);
        }
        (h.fs().recopies.get(), h.block_cache_wide())
    };
    let one = 2000 * COPY_ENTRY_PEAK;
    assert!(
        one < BUDGET / 2 && 3 * one > BUDGET / 2,
        "the premise: two fit"
    );
    // One handle in its build, which the seam holds: what is left of the
    // half is under what the other's asks.
    let held = {
        let _in = a.entered();
        (a.copy_room(2000).unwrap(), a.copy_room(2000).unwrap())
    };
    assert_eq!(building(&db), 2 * one);
    assert_eq!(walks(&b), (0, 1), "no room beside the builds in progress");
    assert_eq!(building(&db), 2 * one, "a refusal takes nothing");
    drop(held.0);
    assert_eq!(building(&db), one);
    assert_eq!(b.scan(b"b", 1, |_, _| {}).unwrap(), 1);
    assert_eq!(b.fs().recopies.get(), 1, "the rent its walks paid is kept");
    assert_eq!(b.block_cache_wide(), 0);
    assert_eq!(building(&db), one, "a build that ended");
    drop(held.1);
    assert_eq!(building(&db), 0);
    // Values past a copy's part of the budget: the build makes none.
    tail(&mut db, "c", 1000, 4000);
    let c = db.reader().unwrap();
    assert_eq!(walks(&c), (1, 1), "the premise: a build that gave up");
    assert_eq!(building(&db), 0, "a build that made no copy");
    let said = caught(|| {
        let _in = a.entered();
        let _room = a.copy_room(2000).unwrap();
        assert_eq!(building(&db), one);
        panic!("a build cut short")
    });
    assert_eq!(said, "a build cut short");
    assert_eq!(building(&db), 0, "a build that panicked");
    drop((a, b, c, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// Under `ReadAdvice::Prefetch` a scan asks each segment for the values up
/// to where it ends and none past, over partitions and pieces alike, a long
/// scan a window at a time; and it hands out what a scan without does.
#[cfg(debug_assertions)]
#[test]
fn a_prefetching_scan_asks_for_what_it_walks() {
    const VALUE: u64 = 1024;
    let d = std::env::temp_dir().join(format!("supdb-next-prefetch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        read_advice: ReadAdvice::Prefetch,
        partition_bytes: Some(256 << 10),
        l0_trigger: 1 << 20,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |i: u32| format!("{i:08}").into_bytes();
    let v = |b: u8| vec![b; VALUE as usize];
    for i in 0..3000 {
        db.put(&key(2 * i), &v(1));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let asked = |db: &Db, from: u32, limit: usize| {
        let _in = db.r.entered();
        db.r.prefetch_walk(&key(from), limit) / VALUE
    };
    let parts = db.levels().0;
    assert!(parts > 3, "the premise: {parts} partitions");
    let first = {
        let _in = db.r.entered();
        db.r.segs()[0].blob.keys()
    };
    // The ranges are rounded to the pages and chunks they lie in, a few
    // values' worth a range.
    let about = |got: u64, want: u64| (want..=want + 16).contains(&got);
    let got = asked(&db, 0, 10);
    assert!(about(got, 10), "{got} values asked for ten");
    // One partition holds the walk, and those ahead of it are left alone.
    db.r.fs().asked_segs.set(0);
    asked(&db, 0, 10);
    assert_eq!(db.r.fs().asked_segs.get(), 1, "of {parts} partitions");
    let got = asked(&db, 0, first + 10);
    assert!(about(got, first as u64 + 10), "{got} over a fence");
    let got = asked(&db, 5980, 100);
    assert!(about(got, 10), "{got} of the last ten");
    // Pieces over every partition, their keys between the partitions'.
    for i in 0..1500 {
        db.put(&key(4 * i + 1), &v(2));
    }
    // And past the last of them, where a piece alone ends the ask.
    for i in 10_000..10_500 {
        db.put(&key(i), &v(3));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 > 0, "the premise: pieces stand");
    let got = asked(&db, 0, 10);
    assert!(about(got, 15), "{got} values asked for ten of two sources");
    let got = asked(&db, 5000, 40);
    assert!(about(got, 60), "{got} values asked for forty, far in");
    let got = asked(&db, 6000, 10);
    assert!(about(got, 10), "{got} values asked for ten of a piece's");
    // In windows, and every key once with its value.
    let h = db.reader().unwrap();
    let scan = |from: u32, limit: usize| {
        let mut out = Vec::new();
        let each = |k: &[u8], v: &[u8]| out.push((k.to_vec(), v[0]));
        let n = h.scan(&key(from), limit, each).unwrap();
        assert_eq!(n, out.len());
        out
    };
    let mut want: Vec<(Vec<u8>, u8)> = (0..3000).map(|i| (key(2 * i), 1)).collect();
    want.extend((0..1500).map(|i| (key(4 * i + 1), 2)));
    want.extend((10_000..10_500).map(|i| (key(i), 3)));
    want.sort();
    let window = {
        let _in = db.r.entered();
        page_of(db.r.state().mean_key_bytes, 1)
    };
    assert!(window < SCAN_REST, "the premise: values make the window");
    let counts = || {
        let s = h.own();
        [&s.scans, &s.blockpath, &s.tried].map(|c| c.load(AtomicOrdering::Relaxed))
    };
    let (before, asks) = (counts(), h.fs().asks.get());
    assert!(scan(0, usize::MAX) == want, "a scan of the whole store");
    let walks = h.fs().asks.get() - asks;
    assert_eq!(walks as usize, want.len() / window + 1, "its walks");
    let one = std::array::from_fn(|i| counts()[i] - before[i]);
    assert_eq!(one, [1, 1, 1], "counted as one scan");
    // And the writer's own, which says each of its scans.
    let said = |db: &Db| {
        let _in = db.r.entered();
        let sh = &db.shared;
        let life = sh.scans_life.load(AtomicOrdering::Relaxed);
        (db.r.state().scans.load(AtomicOrdering::Relaxed), life)
    };
    let was = said(&db);
    assert_eq!(db.scan(b"", usize::MAX, |_, _| {}).unwrap(), want.len());
    assert_eq!(said(&db), (was.0 + 1, was.1 + 1), "the writer's, one scan");
    assert!(
        scan(0, window + 1) == want[..window + 1],
        "one past a window"
    );
    let at = want.partition_point(|w| w.0 < key(1001));
    assert!(scan(1001, 2 * window) == want[at..at + 2 * window], "two");
    // A range and a cursor ask as a scan does, for what they walk.
    let asked = || h.fs().asked.replace(0) / VALUE;
    asked();
    assert_eq!(h.scan_prefix(b"0000", 30, |_, _| {}).unwrap(), 30);
    let got = asked();
    assert!(
        about(got, 30 + 15),
        "{got} values asked for a range of thirty"
    );
    let (mut c, mut n) = (h.cursor(&key(0), 30), 0);
    while c.next_value().unwrap().is_some() {
        n += 1;
    }
    drop(c);
    assert_eq!(n, 30);
    let got = asked();
    assert!(
        about(got, 30 + 15),
        "{got} values asked for a cursor of thirty"
    );
    // One scan too where the forms are given up: a handle's that keeps
    // none, and the writer's own, one start in the window it takes the
    // share of.
    h.forms_off_now.set(true);
    let (before, off) = (counts(), db.forms_off_counts()[2]);
    assert!(scan(0, usize::MAX) == want, "a scan by no form");
    let one = std::array::from_fn(|i| counts()[i] - before[i]);
    assert_eq!(one, [1, 0, 0], "one scan, by no block");
    assert_eq!(db.forms_off_counts()[2], off + 1, "one without the forms");
    // As it was claimed: its drop counts by it.
    h.forms_off_now.set(false);
    drop(h);
    db.shared.zgate.store(zselect::GATE_Z);
    {
        let _in = db.r.entered();
        db.r.forms_off_enter();
    }
    db.r.fs().reuse.set((0, 0));
    let (was, off) = (said(&db), db.forms_off_counts()[2]);
    // From the second key: a start on a sampled one is in no window.
    let n = db.scan(&key(1), usize::MAX, |_, _| {}).unwrap();
    assert_eq!(n, want.len() - 1);
    assert_eq!(
        db.forms_off_counts()[2],
        off + 1,
        "the writer's, by no form"
    );
    assert_eq!(said(&db), (was.0 + 1, was.1 + 1), "said once");
    assert_eq!(db.r.fs().reuse.get().0, 1, "one start");
    assert_eq!(db.block_cache_size().0, 0, "no walk of it built a form");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A walk of the snapshot of unsealed keys stops where it is told to, before
/// the first key not below its bound or at it.
#[test]
fn a_walk_of_a_snapshot_stops_where_it_is_told_to() {
    let d = std::env::temp_dir().join(format!("supdb-next-snap-stop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(&d, Options::default()).unwrap();
    let key = |i: usize| format!("{i:08}").into_bytes();
    for i in 0..100 {
        db.put(&key(i), b"v");
    }
    db.commit().unwrap();
    let h = db.reader().unwrap();
    h.scan(b"", 5, |_, _| {}).unwrap();
    let kept = h.fs().scan_keys.borrow();
    let (_, snap) = kept.as_ref().expect("the premise: a snapshot was taken");
    assert_eq!(snap.len(), 100, "the premise: every key is in it");
    for (from, end, at) in [
        (0, 100, 40),
        (0, 40, 40),
        (0, 10, 40),
        (40, 41, 40),
        (50, 60, 40),
    ] {
        assert_eq!(
            snap.advance_below(from, end, &key(at)),
            at.min(end).max(from)
        );
    }
    assert_eq!(snap.advance_below(100, 101, &key(40)), 100);
    drop(kept);
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of one partition with its tables made and called complete, and a
/// handle to publish for.
fn whole_tables(name: &str) -> (std::path::PathBuf, Db, Reader) {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..1000 {
        db.put(format!("k{k:05}").as_bytes(), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let h = db.reader().unwrap();
    // The forms are published for a handle that scans.
    h.scan(b"", 1, |_: &[u8], _: &[u8]| ()).unwrap();
    scan_and_commit(&mut db);
    (d, db, h)
}

/// A scan and the commit after it, whose pass fills.
fn scan_and_commit(db: &mut Db) {
    db.scan(b"", 1, |_: &[u8], _: &[u8]| ()).unwrap();
    db.put(b"k00500", b"new");
    db.commit().unwrap();
    assert!(db.forms_tables_complete(), "the premise: a whole fill");
}

/// A block marked and then clean -- a merge folded what was over it -- is not
/// marked in the state a freeze makes, where a handle takes it as clean.
#[test]
fn a_freeze_forgets_the_blocks_that_were_marked() {
    let (d, mut db, h) = whole_tables("unmarked");
    {
        let _in = db.r.entered();
        let tables = db.r.fs().tables.borrow();
        let mut held = tables[0].borrow_mut();
        let t = held.as_mut().unwrap();
        // The last block, which neither the scan nor the write below meets.
        let last = 999 / CACHE_BLOCK;
        assert!(last > 500 / CACHE_BLOCK, "the premise: not the write's");
        assert!(t.slots[last].is_none(), "the premise: a clean block");
        t.marked[last] = true;
    }
    db.hold_seal_landing(true);
    db.seal().unwrap();
    scan_and_commit(&mut db);
    assert!(h.canonical_forms().3);
    assert_eq!(h.published_kind(b"k00999"), None);
    db.hold_seal_landing(false);
    drop((h, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A claim that panics before there is a handle gives back its slot and its
/// count: kept, every commit after published for a handle nobody has.
#[test]
fn a_claim_that_panics_gives_its_slot_and_its_count_back() {
    let (d, mut db, h) = whole_tables("claim-panics");
    db.put(b"k00600", b"new");
    db.commit().unwrap();
    let live = || db.shared.live_handles.load(AtomicOrdering::Relaxed);
    let next = db.reader().unwrap().slot;
    assert_eq!(live(), 1, "the premise: one handle");
    {
        // A word every claim's look at the log moves.
        let _tables = db.r.fs().tables.borrow_mut();
        let _pending = db.r.fs().pending.borrow_mut();
        db.r.fs().log_gen.set(u64::MAX);
        let claim = std::panic::AssertUnwindSafe(|| drop(db.reader()));
        std::panic::catch_unwind(claim).unwrap_err();
    }
    assert_eq!(live(), 1, "the count");
    assert_eq!(db.reader().unwrap().slot, next, "the slot");
    drop((h, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// What `f` panicked with.
fn caught(f: impl FnOnce()) -> String {
    let e = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_err();
    match e.downcast::<String>() {
        Ok(s) => *s,
        Err(e) => (*e.downcast::<&str>().unwrap()).to_string(),
    }
}

/// The form a state publishes for the block of `k00500`, taken away and
/// leaked: a claim of complete tables with a block's keys unpublished.
#[cfg(debug_assertions)]
fn unpublish(st: &State) {
    let slot = &st.forms[0][500 / CACHE_BLOCK];
    let was = slot.swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
    assert!(!was.is_null(), "the premise: the block's form");
}

/// A claim of complete tables fails its check with a write read from the log
/// and not filed, of the live table or of a frozen one, and over a key a
/// piece alone holds whatever bounds the writer's table has of the piece.
#[cfg(debug_assertions)]
#[test]
fn a_claim_over_unfiled_writes_or_a_piece_unread_fails_the_check() {
    let (d, mut db, h) = whole_tables("unfiled");
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (1, 1), "the premise: a piece");
    db.scan(b"", 1, |_: &[u8], _: &[u8]| ()).unwrap();
    db.put(b"k00001", b"new");
    db.commit().unwrap();
    assert!(db.forms_tables_complete(), "the premise: a whole fill");
    let _in = db.r.entered();
    let (st, fs) = (db.r.state(), db.r.fs());
    db.r.check_published(st, 0);
    fs.pending.borrow_mut().push((0, 0, false, 0));
    let said = caught(|| db.r.check_published(st, 0));
    assert!(said.contains("read and not filed"), "{said}");
    fs.pending.borrow_mut().clear();
    let table = st.mem.clone();
    fs.pending_frozen
        .borrow_mut()
        .push((table, vec![(0, 0, false, 0)]));
    let said = caught(|| db.r.check_published(st, 0));
    assert!(said.contains("read and not filed"), "{said}");
    fs.pending_frozen.borrow_mut().clear();
    db.r.check_published(st, 0);
    unpublish(st);
    fs.tables.borrow()[0]
        .borrow_mut()
        .as_mut()
        .unwrap()
        .pieces
        .clear();
    let said = caught(|| db.r.check_published(st, 0));
    assert!(said.contains("(0, 0, 0, 1)"), "{said}");
    assert_eq!(fs.unchecked.get(), 0, "every partition checked");
    drop(_in);
    drop((h, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A copy whose count of dead bytes is wrong is caught within as many
/// patches as it has entries, and is summed at no more than one of them.
#[cfg(debug_assertions)]
#[test]
fn a_copys_dead_bytes_are_checked_once_in_its_entries() {
    let (d, db, h) = whole_tables("dead");
    let mut blk = CachedBlock::default();
    for _ in 0..10 {
        blk.begin(b"key");
        blk.push(b"value");
        blk.end();
    }
    for _ in 0..30 {
        db.r.check_dead(&blk);
    }
    blk.dead = 1;
    for _ in 0..9 {
        db.r.check_dead(&blk);
    }
    let said = caught(|| db.r.check_dead(&blk));
    assert!(said.contains("dead bytes disagree"), "{said}");
    drop((h, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle's grant of the raw records' place ends as the writer's does: at
/// the handle's scan after a point read came near, the budget what it was
/// before; and with the handle. One handle's end leaves another's standing.
#[test]
fn a_handles_grant_of_the_records_place_is_given_back() {
    let d = std::env::temp_dir().join(format!("supdb-next-grant-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        publish_in_background: false,
        scan_cache_ahead: false,
        scan_cache_copies_fit: true,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..3000 {
        db.put(format!("k{k:05}").as_bytes(), &[b'x'; 96]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let scan = |h: &Reader| h.scan(b"", 100, |_, _| {}).unwrap();
    let grant = |h: &Reader| {
        let _in = h.entered();
        assert!(h.grant_copies(1 << 30, 4096), "the premise: a grant");
    };
    let stand = |db: &Db| db.shared.copies_stand.load(AtomicOrdering::Acquire);
    let beside = |db: &Db| match &db.maint {
        MaintHome::Here(m) => m.place_beside(),
        MaintHome::Away(_) => panic!("the premise: segment work done inline"),
    };
    let (a, b) = (db.reader().unwrap(), db.reader().unwrap());
    scan(&a);
    scan(&b);
    assert!(db.points_far(), "the premise: no point read is near");
    grant(&a);
    grant(&a);
    assert_eq!(stand(&db), 1, "a grant made again is one");
    grant(&b);
    assert_eq!(stand(&db), 2);
    drop(b);
    assert_eq!(stand(&db), 1, "a dropped handle's grant");
    // Far still, the scan leaves the grant.
    db.put(b"k00001", b"y");
    db.commit().unwrap();
    scan(&a);
    assert_eq!(stand(&db), 1, "a grant with no point read near");
    assert!(beside(&db), "a grant that stands");
    assert_eq!(a.count(b"k00002").unwrap(), 1);
    assert!(!db.points_far(), "the premise: a point read is near");
    // A handle that reads only points from here on makes no scan to give its
    // grant back at: the segment work reads none all the same.
    assert_eq!(stand(&db), 1, "the premise: a grant nobody looked at");
    assert!(!beside(&db), "a grant a point read ended");
    db.put(b"k00001", b"z");
    db.commit().unwrap();
    scan(&a);
    assert_eq!(stand(&db), 0, "a grant past a point read come near");
    let before = db.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
    assert_eq!(a.fs().auto_grown.get(), before, "the budget it was");
    assert_eq!(
        db.shared.cache_copies_revokes.load(AtomicOrdering::Relaxed),
        1
    );
    drop(a);
    assert_eq!(stand(&db), 0, "a grant given back once");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A grant is of the store's budget, of which a handle has what the others
/// leave: held to its place, or given back, beside another handle's bytes it
/// leaves the handle the share it had.
#[test]
fn a_grant_held_or_given_back_is_of_the_whole_budget() {
    let d = std::env::temp_dir().join(format!("supdb-next-whole-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        scan_cache_copies_fit: true,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..3000 {
        db.put(format!("k{k:05}").as_bytes(), &[b'x'; 96]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let (a, b) = (db.reader().unwrap(), db.reader().unwrap());
    assert_eq!(a.scan(b"", 100, |_, _| {}).unwrap(), 100);
    let _in = a.entered();
    let grown = db.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed) + (600 << 20);
    a.fs().auto_grown.set(grown);
    b.set_cache_bytes(grown / 3);
    let before = a.cache_budget();
    assert_eq!(before, grown - grown / 3, "the premise: a share");
    let room = 4 * grown as u64;
    a.fs().auto_cut.set(1 << 20);
    assert!(a.grant_copies(room, before), "the premise: a grant");
    a.fs().auto_base.set(grown);
    let granted = a.cache_budget();
    let own = db.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed) as u64;
    let step = zselect::grow_step(room, own) as usize;
    assert_eq!(granted, before + step, "a step of the place");
    a.hold_copies_place(room);
    assert_eq!(a.cache_budget(), granted, "held to the same place");
    assert!(a.give_copies_back());
    assert_eq!(a.cache_budget(), before, "given back");
    // The store's own budget shrunk between the look and the grant, which is
    // counted all the same, whether one stood or not.
    let stand = || db.shared.copies_stand.load(AtomicOrdering::Acquire);
    for stood in [false, true] {
        let own = db.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        a.fs().auto_own.set(own + 1);
        assert_eq!(stand(), usize::from(stood), "the premise");
        assert!(a.grant_copies(room, before), "the premise: a grant");
        assert_eq!(a.fs().auto_own.get(), own, "the premise: it shrank");
        assert!(a.fs().auto_credit.get());
        assert_eq!(stand(), 1, "one grant stands, {stood}");
    }
    assert!(a.give_copies_back());
    assert_eq!(stand(), 0);
    drop(_in);
    drop((a, b, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A cache's own budget grows by steps of an eighth of what there is, and
/// what one cache was granted and has not filled is out of every other's
/// room, once: filled it is the reading's, and given back it is nobody's.
#[test]
fn a_cache_grows_by_steps_and_leaves_out_what_another_was_granted() {
    let d = std::env::temp_dir().join(format!("supdb-next-steps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    const PAGE: u64 = 64 << 20;
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_budget(PAGE);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        scan_cache_auto_bytes: 1 << 20,
        zpages: ZPages::Off,
        zpages_inject: Some(inject.clone()),
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let unfilled = |db: &Db| db.shared.own().unfilled();
    let step = (PAGE / 8) as usize;
    let (a, b) = (db.reader().unwrap(), db.reader().unwrap());
    let (in_a, in_b) = (a.entered(), b.entered());
    let over = (1 << 20) + 1;
    let op = db.op();
    db.r.set_cache_bytes(over);
    // What it was short by before is no part of what it grows to.
    db.r.fs().auto_cut.set(step);
    assert!(db.r.grow_auto_budget());
    assert_eq!(db.r.cache_budget(), over + step, "a step and not the room");
    assert_eq!(unfilled(&db), step);
    // Half of it filled is half of it out of the next one's room, which the
    // budget left holds nothing but.
    db.r.set_cache_bytes(over + step / 2);
    assert_eq!(unfilled(&db), step - step / 2);
    inject.set_budget((step - step / 2) as u64);
    a.set_cache_bytes(over);
    assert!(!a.grow_auto_budget(), "room another cache was granted");
    inject.set_budget(PAGE);
    assert!(a.grow_auto_budget());
    let left = (PAGE as usize - (step - step / 2)) / 8;
    assert_eq!(a.cache_budget(), over + left, "a step of what is left");
    assert_eq!(unfilled(&db), step - step / 2 + left);
    // A fall of a cache's bytes is its to fill again; another handle's is
    // counted beside it; a handle dropped lacks nothing.
    a.set_cache_bytes(over + left);
    assert_eq!(unfilled(&db), step - step / 2);
    a.set_cache_bytes(over);
    assert_eq!(unfilled(&db), step - step / 2 + left);
    b.set_cache_bytes(over);
    drop(in_a);
    drop(a);
    assert_eq!(unfilled(&db), step - step / 2);
    assert!(b.grow_auto_budget());
    drop(in_b);
    drop(b);
    assert_eq!(unfilled(&db), step - step / 2);
    // What the store's room loses is off the grant, what another program
    // came to hold with it, and back when the room is.
    let own = |n: usize| db.shared.auto_cache_bytes.store(n, AtomicOrdering::Relaxed);
    own(1 << 19);
    assert_eq!(db.r.cache_budget(), over + step - (4 << 20));
    db.r.set_cache_bytes(over);
    assert_eq!(unfilled(&db), step - (4 << 20));
    own(1 << 20);
    assert_eq!(db.r.cache_budget(), over + step);
    db.r.set_cache_bytes(over + 1);
    assert_eq!(unfilled(&db), step - 1);
    db.r.set_cache_bytes(0);
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A budget grown into room the others then take is cut by what the memory
/// is read short, to the store's own at the least, the part not filled
/// first of all; and it comes back by steps where the room does.
#[test]
fn a_grown_budget_gives_way_to_what_the_others_come_to_hold() {
    const MIB: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-gives-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let op = db.op();
    let (r, at) = (&db.r, AtomicOrdering::Relaxed);
    db.shared.auto_cache_bytes.store(100 * MIB, at);
    r.set_cache_bytes(260 * MIB);
    r.fs().auto_own.set(100 * MIB);
    r.fs().auto_grown.set(300 * MIB);
    r.grant_to(300 * MIB);
    let unfilled = || db.shared.own().unfilled();
    assert_eq!((r.cache_budget(), unfilled()), (300 * MIB, 40 * MIB));
    // Of a gibibyte, 64 the margin: 920 held and 40 promised is the whole.
    let read = |anon: usize| zselect::Budget::of(1 << 30, (anon * MIB) as u64, None);
    r.hold_grown(&read(920));
    assert_eq!(r.cache_budget(), 300 * MIB, "nothing short");
    r.hold_grown(&read(970));
    assert_eq!(r.cache_budget(), 250 * MIB, "short by fifty");
    assert_eq!(unfilled(), 0, "and nothing promised");
    // The cache as it was brought to its budget, and the others' growth
    // past all it has to give.
    r.set_cache_bytes(250 * MIB);
    r.hold_grown(&read(960));
    assert_eq!(r.cache_budget(), 250 * MIB, "the memory as it was left");
    r.hold_grown(&read(1000));
    assert_eq!(r.cache_budget(), 210 * MIB, "short by forty more");
    r.hold_grown(&read(4000));
    assert_eq!(r.cache_budget(), 100 * MIB, "the store's own");
    // Room again: a step of what there is, at least of the store's own, and
    // no further than where it was.
    r.set_cache_bytes(100 * MIB);
    r.hold_grown(&read(560));
    assert_eq!(r.cache_budget(), 150 * MIB, "an eighth of four hundred");
    assert_eq!(unfilled(), 50 * MIB);
    r.set_cache_bytes(150 * MIB);
    r.hold_grown(&read(955));
    assert_eq!(r.cache_budget(), 155 * MIB, "and no more than there is");
    for _ in 0..20 {
        r.hold_grown(&read(0));
    }
    assert_eq!(r.cache_budget(), 300 * MIB, "where it had grown to");
    let cuts = || [0, 1].map(|i| db.shared.cache_cuts[i].load(at));
    assert_eq!(cuts(), [3, 1], "cut three times, and back once");
    r.hold_grown(&read(4000));
    r.hold_grown(&read(4000));
    assert_eq!(cuts(), [4, 1], "nothing left to cut");
    r.fs().auto_cut.set(0);
    // Of the one budget are the forms being made, and the ones a sweep found
    // held by pins, up to a quarter of the store's own.
    let own = db.shared.own();
    for (n, beside, most) in [
        (0, &*own.forms_held, 25 * MIB),
        (1, &own.forms_made, 300 * MIB),
    ] {
        beside.store(20 * MIB, at);
        assert_eq!(r.cache_budget(), 280 * MIB, "{n}");
        r.set_cache_bytes(80 * MIB);
        assert!(r.cache_within_own(), "{n}");
        r.set_cache_bytes(81 * MIB);
        assert!(!r.cache_within_own(), "{n}");
        beside.store(400 * MIB, at);
        // A budget yet, of nothing.
        assert_eq!(r.cache_budget(), (300 * MIB - most).max(1), "{n}");
        beside.store(0, at);
    }
    // Of what a stated memory has granted, a quarter of that.
    own.forms_held.store(20 * MIB, at);
    let grant = own.cache_grants[0].swap(40 * MIB, at);
    assert_eq!(own.forms_beside(100 * MIB), 10 * MIB);
    own.cache_grants[0].store(grant, at);
    own.forms_held.store(0, at);
    // And not the ones that wait for a sweep or a publish.
    own.forms_over.store(400 * MIB, at);
    own.forms_kept.store(400 * MIB, at);
    assert_eq!(r.cache_budget(), 300 * MIB);
    own.forms_over.store(0, at);
    own.forms_kept.store(0, at);
    r.set_cache_bytes(0);
    r.grant_to(0);
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Of a budget the writer's cache grew beside forms that were made, what it
/// lacks is said to the others whole: less the forms while they are its to
/// take, and with them where they are dropped untaken.
#[test]
fn a_budget_grown_beside_forms_made_is_promised_whole() {
    const MIB: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-promised-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_budget(800 * MIB as u64);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        scan_cache_auto_bytes: 100 * MIB,
        zpages: ZPages::Off,
        zpages_inject: Some(inject.clone()),
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let (a, op) = (db.reader().unwrap(), db.op());
    let (r, at) = (&db.r, AtomicOrdering::Relaxed);
    let own = db.shared.table_pool.3.clone();
    let mut made = FormsMade {
        own: own.clone(),
        bytes: 0,
    };
    made.add(200 * MIB);
    own.forms_held.store(20 * MIB, at);
    r.set_cache_bytes(100 * MIB + 1);
    assert!(r.grow_auto_budget(), "the premise: grown");
    let whole = r.whole_budget();
    assert_eq!(whole, 420 * MIB + 1, "a step past what stood");
    let lacks = |beside: usize| {
        let lack = whole - beside * MIB - r.fs().cache_bytes.get();
        assert_eq!(r.cache_budget() - r.fs().cache_bytes.get(), lack);
        assert_eq!(own.unfilled(), lack, "with {beside} MiB beside");
    };
    lacks(220);
    made.taken(150 * MIB);
    r.set_cache_bytes(250 * MIB + 1);
    lacks(70);
    drop(made);
    lacks(20);
    own.forms_held.store(0, at);
    lacks(0);
    // And is out of the room another's grows into, and not of its own.
    inject.set_budget(170 * MIB as u64);
    let _in = a.entered();
    a.set_cache_bytes(100 * MIB + 1);
    assert!(!a.grow_auto_budget(), "room the writer's has");
    r.set_cache_bytes(420 * MIB + 1);
    assert_eq!(own.unfilled(), 0, "filled");
    assert!(a.grow_auto_budget());
    let theirs = own.unfilled();
    assert!(theirs > 0, "the premise: granted");
    r.set_cache_bytes(0);
    assert_eq!(own.unfilled(), whole + theirs);
    let room = r.grant_page_budget();
    assert_eq!(
        room,
        Some((170 * MIB - theirs) as u64),
        "its own is its room"
    );
    a.set_cache_bytes(0);
    drop(_in);
    r.grant_to(0);
    drop((a, op));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The look at a grown budget is the commit's, and reads the store's own
/// memory: of one stated, what its other owners came to hold.
#[test]
fn a_commit_looks_at_what_the_others_hold_of_a_stated_memory() {
    const MIB: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-looks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        memory_budget: Some(1 << 30),
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let op = db.op();
    let (r, at) = (&db.r, AtomicOrdering::Relaxed);
    let own = db.shared.auto_cache_bytes.load(at);
    r.fs().auto_own.set(own);
    r.fs().auto_grown.set(own + 300 * MIB);
    r.hold_budget_look();
    assert_eq!(r.cache_budget(), own + 300 * MIB, "room for all of it");
    // Looked at just now.
    db.shared.own().memos.fetch_add(1100 << 20, at);
    let now = std::time::Instant::now();
    r.fs().credit_looked.set(Some(now + SETTLE_ROOM_PERIOD));
    r.hold_budget_look();
    assert_eq!(r.cache_budget(), own + 300 * MIB, "not looked at again");
    r.fs().credit_looked.set(None);
    r.hold_budget_look();
    let cut = r.fs().auto_cut.get();
    assert!(cut >= 100 * MIB, "{cut} B given up");
    assert_eq!(r.cache_budget(), own + 300 * MIB - cut);
    db.shared.own().memos.fetch_sub(1100 << 20, at);
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A cache at its budget sheds what a build takes and no more, with every
/// form published: what it has shed waits in the store's list for a sweep,
/// which comes at an operation's end, and is not taken for what a pin
/// holds. And beside a pin that stands, where a shed form frees nothing,
/// the cache gives up the quarter pins are allowed and keeps the rest.
#[test]
fn a_shed_that_frees_nothing_yet_asks_for_no_other() {
    let d = std::env::temp_dir().join(format!("supdb-next-shed-once-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = |budget| Options {
        partition_bytes: Some(64 << 10),
        l0_trigger: 64,
        scan_cache_ahead: false,
        scan_cache_bytes: budget,
        zpages: ZPages::Off,
        upkeep: Upkeep::Inline,
        ..Options::default()
    };
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    const KEYS: u32 = 40_000;
    {
        let mut db = Db::create(&d, opts(0)).unwrap();
        for step in [1, 3] {
            for k in (0..KEYS).step_by(step) {
                db.put(&key(k), &[7u8; 100]);
            }
            db.commit().unwrap();
            if step == 1 {
                db.flush().unwrap();
            } else {
                db.seal().unwrap();
            }
        }
        db.settle().unwrap();
        assert!(db.levels().1 > 0, "the premise: pieces over the partitions");
    }
    let budget = 1 << 20;
    let held = |db: &Db| db.r.fs().cache_bytes.get();
    let sheds = |db: &Db| db.r.fs().sheds.get();
    let scan = |db: &mut Db, from: u32, n: usize| {
        assert_eq!(db.scan(&key(from), n, |_, _| {}).unwrap(), n);
    };
    let full = |db: &mut Db| {
        scan(db, 0, KEYS as usize / 2);
        db.put(&key(0), b"again");
        db.commit().unwrap();
        assert!(sheds(db) > 0, "the premise: the budget binds");
        assert!(held(db) > budget - budget / 8, "the premise: a cache full");
        assert!(db.forms_in_states().0 > 100, "the premise: published");
    };

    // One operation that builds some twenty blocks.
    let mut db = Db::open(&d, opts(budget)).unwrap();
    let r = db.reader().unwrap();
    r.scan(&key(0), 10, |_, _| {}).unwrap();
    full(&mut db);
    let (was, built) = (sheds(&db), db.blocks_built());
    scan(&mut db, KEYS / 2 + 1000, 1000);
    let now = db.blocks_built();
    let built = now.0 + now.1 - built.0 - built.1;
    assert!((10..100).contains(&built), "the premise: {built} built");
    let shed = sheds(&db) - was;
    assert!(
        shed <= built + built / 2 + 2,
        "{shed} shed for {built} built"
    );
    assert!(held(&db) > budget / 2, "{} B left", held(&db));
    drop((r, db));

    // A hundred commits beside a scan in progress, each of which reads on.
    let mut db = Db::open(&d, opts(budget)).unwrap();
    let r = db.reader().unwrap();
    r.scan(&key(0), 10, |_, _| {}).unwrap();
    full(&mut db);
    let shared = db.shared.clone();
    let own = shared.own();
    let of = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
    let mut begun = false;
    r.scan(&key(0), 10, |_, _| {
        if std::mem::replace(&mut begun, true) {
            return;
        }
        for i in 0..100u32 {
            let k = (i * 397) % KEYS;
            db.put(&key(k), b"once more");
            db.commit().unwrap();
            scan(&mut db, k, 1000.min((KEYS - k) as usize));
            let left = held(&db);
            assert!(left > budget / 2, "commit {i}: {left} B left of {budget}");
            assert!(left < budget - of(&own.forms_held).min(budget / 4) + budget / 16);
        }
        assert!(
            of(&own.forms_held) > budget / 4,
            "the premise: held past it"
        );
    })
    .unwrap();
    // The scan over, nothing is held once a sweep has freed what it held,
    // whoever's; nor what a commit replaces under its own pin alone.
    crate::bytes::wait_for("the scan's forms freed", || {
        db.r.sweep_retired_forms();
        of(&own.forms_kept) < budget / 4
    });
    assert_eq!(of(&own.forms_held), 0, "held by nobody");
    let mut waited = 0;
    for i in 0..8u32 {
        scan(&mut db, i * 97, 100);
        db.put(&key(i * 97 + 1), b"last");
        db.commit().unwrap();
        waited = waited.max(of(&own.forms_kept));
        assert_eq!(of(&own.forms_held), 0, "commit {i}: its own pin's");
    }
    assert!(waited > 0, "the premise: some a sweep left");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// The writer's cache, within its budget, is bound by the forms a pin holds
/// beside it for as long as the pin holds them: it is filled again after.
#[test]
fn a_cache_bound_by_what_stood_beside_it_is_free_when_that_goes() {
    let d = std::env::temp_dir().join(format!("supdb-next-bound-beside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    // Room for the fills' forms, whatever the machine reads back from its
    // device as the test runs: with none a commit builds nothing, and a
    // cache past its budget is bound by a later one.
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_refault_rate(0.0);
    let opts = |auto| Options {
        zpages_inject: Some(inject.clone()),
        partition_bytes: Some(64 << 10),
        l0_trigger: 64,
        scan_cache_ahead: false,
        scan_cache_auto_bytes: auto,
        zpages: ZPages::Off,
        upkeep: Upkeep::Inline,
        ..Options::default()
    };
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    const KEYS: u32 = 20_000;
    {
        let mut db = Db::create(&d, opts(1 << 30)).unwrap();
        for step in [1, 3] {
            for k in (0..KEYS).step_by(step) {
                db.put(&key(k), &[7u8; 100]);
            }
            db.commit().unwrap();
            if step == 1 {
                db.flush().unwrap();
            } else {
                db.seal().unwrap();
            }
        }
        db.settle().unwrap();
    }
    let fill = |db: &mut Db| {
        for i in 0..3u32 {
            assert_eq!(
                db.scan(&key(0), KEYS as usize, |_, _| {}).unwrap(),
                KEYS as usize
            );
            db.put(&key(i), b"again");
            db.commit().unwrap();
        }
        assert!(db.r.fs().tables_complete.get(), "the premise: complete");
        db.r.fs().cache_bytes.get()
    };
    let all = {
        let mut db = Db::open(&d, opts(1 << 30)).unwrap();
        let r = db.reader().unwrap();
        r.scan(&key(0), 10, |_, _| {}).unwrap();
        fill(&mut db)
    };
    // A budget that holds it all, and not the forms of a scan beside it.
    let mut db = Db::open(&d, opts(all + all / 10)).unwrap();
    let r = db.reader().unwrap();
    r.scan(&key(0), 10, |_, _| {}).unwrap();
    fill(&mut db);
    let shared = db.shared.clone();
    let any = || shared.cache_bound_any.load(AtomicOrdering::Acquire);
    assert!(!db.r.fs().cache_bound.get() && !any(), "the premise: free");
    let mut begun = false;
    r.scan(&key(0), 10, |_, _| {
        if std::mem::replace(&mut begun, true) {
            return;
        }
        for i in 0..200u32 {
            db.put(&key((i * 397) % KEYS), b"once more");
            db.commit().unwrap();
        }
        assert!(db.r.fs().cache_bound.get() && any(), "bound beside it");
        assert!(db.r.fs().cache_bytes.get() < all, "the premise: shed");
    })
    .unwrap();
    for i in 0..3u32 {
        db.put(&key(i), b"after");
        db.commit().unwrap();
    }
    assert!(!db.r.fs().cache_bound.get() && !any(), "nothing beside it");
    assert!(db.r.fs().tables_complete.get(), "filled again");
    // Past a budget of so many bytes with nothing beside it is bound for
    // good, whatever room the memory has.
    let bindings = || shared.cache_bindings.load(AtomicOrdering::Relaxed);
    let before = bindings();
    let budget = db.r.whole_budget();
    db.shared
        .auto_cache_bytes
        .store(budget / 4, AtomicOrdering::Relaxed);
    for i in 0..4u32 {
        assert_eq!(db.scan(&key(0), 5000, |_, _| {}).unwrap(), 5000);
        db.put(&key(i), b"at last");
        db.commit().unwrap();
        if i > 0 {
            assert!(db.r.fs().cache_bound.get() && any(), "commit {i}");
            assert!(!db.r.fs().bound_beside.get(), "commit {i}");
        }
    }
    assert_eq!(bindings(), before + 1, "bound once");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A cache bound to the store's own budget by a reading of the memory is
/// free again where a later one leaves room for what it held and a quarter,
/// and no sooner: the writer's and a caller's handle's alike.
#[test]
fn a_cache_bound_by_the_memory_is_free_when_there_is_room_again() {
    let d = std::env::temp_dir().join(format!("supdb-next-bound-room-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_refault_rate(0.0);
    inject.set_budget(1);
    let opts = Options {
        zpages_inject: Some(inject.clone()),
        partition_bytes: Some(64 << 10),
        l0_trigger: 64,
        scan_cache_ahead: false,
        scan_cache_auto_bytes: 256 << 10,
        zpages: ZPages::Off,
        upkeep: Upkeep::Inline,
        ..Options::default()
    };
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    const KEYS: u32 = 20_000;
    let mut db = Db::create(&d, opts).unwrap();
    for step in [1, 3] {
        for k in (0..KEYS).step_by(step) {
            db.put(&key(k), &[7u8; 100]);
        }
        db.commit().unwrap();
        if step == 1 {
            db.flush().unwrap();
        } else {
            db.seal().unwrap();
        }
    }
    db.settle().unwrap();
    let r = db.reader().unwrap();
    let mut i = 0;
    let mut turn = |db: &mut Db| {
        for _ in 0..3 {
            let all = KEYS as usize;
            assert_eq!(db.scan(&key(0), all, |_, _| {}).unwrap(), all);
            assert_eq!(r.scan(&key(0), all, |_, _| {}).unwrap(), all);
            db.put(&key(i), b"again");
            db.commit().unwrap();
            i += 1;
        }
    };
    let shared = db.shared.clone();
    let any = || shared.cache_bound_any.load(AtomicOrdering::Acquire);
    turn(&mut db);
    for (r, who) in [(&db.r, "the writer's"), (&r, "the handle's")] {
        let fs = r.fs();
        assert!(fs.cache_bound.get(), "the premise: {who} bound");
        assert!(!fs.bound_beside.get(), "the premise: {who} by itself");
    }
    assert!(any());
    // To the byte: what the cache held as it bound and a quarter, less what
    // it holds now, past what the reads need.
    const FAR: u64 = 1 << 40;
    for (r, who) in [(&db.r, "the writer's"), (&r, "the handle's")] {
        let _op = r.entered();
        let fs = r.fs();
        inject.set_budget(FAR);
        let need = FAR - r.settle_room_bytes(r.grant_page_budget().unwrap()) as u64;
        let (at, now) = (fs.bound_at.get(), fs.cache_bytes.get());
        assert!(
            now > 0 && now < at,
            "the premise: {who} shed since, {now} of {at}"
        );
        let least = need + (at + at / 4 - now) as u64;
        inject.set_budget(least - 1);
        r.hold_budget_look();
        assert!(fs.cache_bound.get(), "{who} a byte short");
        inject.set_budget(least);
        r.hold_budget_look();
        assert!(!fs.cache_bound.get(), "{who} with room again");
        fs.cache_bound.set(true);
        inject.set_budget(1);
    }
    shared.cache_bound_any.store(true, AtomicOrdering::Release);
    turn(&mut db);
    assert!(db.r.fs().cache_bound.get() && any(), "no room");
    inject.set_budget(1 << 30);
    turn(&mut db);
    assert!(!db.r.fs().cache_bound.get() && !any(), "room again");
    assert!(!r.fs().cache_bound.get(), "room again for the handle's");
    assert!(db.r.fs().tables_complete.get(), "filled again");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle bound by its part of a budget others hold, with nothing in its
/// own cache, is not free for a room of nothing: the part it could not pass
/// is what there must be room for.
#[test]
fn a_cache_bound_empty_waits_for_room_for_its_part() {
    let d = std::env::temp_dir().join(format!("supdb-next-bound-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let inject = std::sync::Arc::new(ZInject::new());
    let opts = Options {
        zpages_inject: Some(inject.clone()),
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        scan_cache_auto_bytes: 8 << 20,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let _in = r.entered();
    let fs = r.fs();
    let part = r.cache_budget();
    assert!(part > 0 && fs.cache_bytes.get() == 0, "the premise");
    r.bind_cache();
    let of = |room: usize| {
        inject.set_budget(room as u64);
        r.hold_budget_look();
        !fs.cache_bound.get()
    };
    assert_eq!(db.shared.own().unfilled(), fs.unfilled.get(), "premise");
    assert!(!of(1) && !of(part + part / 4 - 1), "short of its part");
    assert!(of(part + part / 4));
    drop(_in);
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// The look at a budget that has bound and the look at one that has grown
/// each keep their own period: a commit that makes the one makes the other.
#[test]
fn a_bound_budgets_look_puts_the_grown_ones_off_by_nothing() {
    let d = std::env::temp_dir().join(format!("supdb-next-bound-looks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let op = db.op();
    let fs = db.r.fs();
    db.shared.auto_cache_bytes.store(1, AtomicOrdering::Relaxed);
    fs.auto_grown.set(2);
    fs.bound_at.set(1 << 60);
    fs.cache_bound.set(true);
    fs.credit_looked.set(None);
    db.r.bound_look();
    let looked = fs.bound_looked.get();
    assert!(looked.is_some() && fs.cache_bound.get(), "the premise");
    assert!(
        fs.credit_looked.get().is_none(),
        "the grown one's is its own"
    );
    db.r.hold_budget_look();
    assert!(fs.credit_looked.get().is_some());
    assert_eq!(fs.bound_looked.get(), looked, "within its period");
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Under a stated memory a pin's forms take a quarter of what the writer's
/// cache was granted of it and not of what it may be granted, and a cache
/// that comes to the rest asks for more.
#[test]
fn a_pins_forms_leave_a_stated_grant_most_of_itself() {
    const MIB: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-grant-left-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        memory_budget: Some(256 * MIB as u64),
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let op = db.op();
    let (r, own, at) = (&db.r, db.shared.own(), AtomicOrdering::Relaxed);
    assert_eq!(r.cache_own(), 32 * MIB, "the premise: an eighth");
    own.cache_grants[0].store(10 * MIB, at);
    r.set_cache_bytes(5 * MIB);
    own.forms_held.store(8 * MIB, at);
    assert_eq!(r.cache_budget(), 7 * MIB + MIB / 2, "three quarters");
    r.set_cache_bytes(7 * MIB);
    assert!(r.cache_budget() > 8 * MIB, "{} B", r.cache_budget());
    own.forms_held.store(0, at);
    r.set_cache_bytes(0);
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A grant of the records' place given back while the forms beside the
/// writer's cache take all it is returned to leaves the budget where it was
/// before the grant, and says so to every other thread.
#[test]
fn a_grant_given_back_beside_forms_made_says_the_budget_that_stands() {
    const MIB: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-budget-returned-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        scan_cache_auto_bytes: 100 * MIB,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let op = db.op();
    let (r, own, at) = (&db.r, db.shared.own(), AtomicOrdering::Relaxed);
    let fs = r.fs();
    fs.auto_own.set(100 * MIB);
    fs.auto_base.set(300 * MIB);
    fs.auto_grown.set(400 * MIB);
    fs.auto_credit.set(true);
    db.shared.copies_stand.fetch_add(1, at);
    r.grant_to(400 * MIB);
    own.forms_made.store(320 * MIB, at);
    assert!(r.give_copies_back());
    assert_eq!(r.whole_budget(), 300 * MIB, "the premise: a budget grown");
    assert_eq!(own.writer_grown.load(at), 300 * MIB);
    own.forms_made.store(0, at);
    assert_eq!(own.unfilled(), 300 * MIB, "the cache's to fill");
    // And as the memory's limit comes down, where the cache next moves.
    db.shared.auto_cache_bytes.store(90 * MIB, at);
    r.set_cache_bytes(MIB);
    assert_eq!(own.writer_grown.load(at), 220 * MIB);
    r.set_cache_bytes(0);
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Under a stated memory the writer's cache is granted what it and the forms
/// beside it hold and a step more, so that a reading leaves the cache what
/// it has and the next ask waits for the step to be filled.
#[test]
fn a_stated_grant_is_of_the_cache_and_the_forms_beside_it() {
    const MIB: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-grant-beside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        memory_budget: Some(512 * MIB as u64),
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let op = db.op();
    let (r, own, at) = (&db.r, db.shared.own(), AtomicOrdering::Relaxed);
    assert_eq!(r.cache_own(), 64 * MIB, "the premise: an eighth");
    own.cache_grants[0].store(60 * MIB, at);
    r.set_cache_bytes(30 * MIB);
    own.forms_made.store(20 * MIB, at);
    own.grant(512 * MIB as u64, false);
    let grant = || own.cache_grants[0].load(at);
    assert_eq!(grant(), 64 * MIB, "all of its part, with room for it");
    let theirs = own.cache_grants[1].load(at);
    assert_eq!(theirs, 4 * MIB, "a step, of handles that hold nothing");
    // With next to nothing left, what is held and little more.
    let short = zselect::Budget::stated(512 * MIB as u64, own.total()).budget as usize;
    own.memos.fetch_add((short - 8 * MIB) as u64, at);
    own.grant(512 * MIB as u64, false);
    assert_eq!(grant(), 54 * MIB, "fifty held and half of what is left");
    assert_eq!(r.cache_budget(), 34 * MIB, "nothing to shed");
    own.memos.fetch_sub((short - 8 * MIB) as u64, at);
    // Forms being made bring the grant near as the cache's own do.
    assert_eq!(r.cache_budget(), 34 * MIB, "a whole step left");
    assert!(r.cache_within_own(), "and no budget to work out");
    let (step, held) = (own.cache_seed() as usize, 50 * MIB);
    assert_eq!(step, 4 * MIB, "the premise: a step");
    assert!(own.within_grant(held + step / 2, 20 * MIB));
    assert!(
        !own.within_grant(held + step / 2 - 1, 20 * MIB),
        "a part cut"
    );
    own.forms_made.store(23 * MIB, at);
    assert!(!r.cache_within_own(), "under half a step left is asked for");
    assert_eq!(r.cache_budget(), 41 * MIB, "asked for, and all granted");
    assert!(r.cache_within_own());
    // A caller's handle's grant is of the handles' forms alone.
    let a = db.reader().unwrap();
    let a_in = a.entered();
    own.cache_grants[1].store(10 * MIB, at);
    own.forms_made.store(0, at);
    own.forms_held.store(16 * MIB, at);
    assert_eq!(a.cache_budget(), 10 * MIB, "none of the pins' forms");
    own.forms_held.store(0, at);
    drop(a_in);
    drop(a);
    r.set_cache_bytes(0);
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle that asks for more of a stated memory under a state a freeze has
/// replaced sets the top of the table that is live, and one whose pin has an
/// end, which reaches no table since, sets none and has its grant.
#[test]
fn a_grant_asked_for_past_a_freeze_sets_the_live_tables_top() {
    const MIB: usize = 1 << 20;
    let d = std::env::temp_dir().join(format!("supdb-next-regrant-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        memory_budget: Some(512 * MIB as u64),
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let held = db.reader().unwrap();
    held.snapshot();
    assert_ne!(held.upto.get(), u64::MAX, "the premise: a pin with an end");
    let a = db.reader().unwrap();
    let a_in = a.entered();
    let was = a.state().mem.clone();
    db.hold_seal_landing(true);
    db.put(b"k", b"w");
    db.commit().unwrap();
    db.seal().unwrap();
    let live = {
        let _op = db.op();
        db.r.state().mem.clone()
    };
    assert!(
        !std::sync::Arc::ptr_eq(&was, &live),
        "the premise: a freeze"
    );
    let own = db.shared.own();
    let at = AtomicOrdering::Relaxed;
    let mark = |r: &Reader| {
        was.charge.set_room(MIB, 0);
        live.charge.set_room(MIB, 0);
        own.cache_grants[1].store(4 * MIB, at);
        r.set_cache_bytes(4 * MIB);
        let budget = r.cache_budget();
        r.set_cache_bytes(0);
        assert!(budget > 4 * MIB, "granted {budget} B");
        (was.charge.top() == MIB, live.charge.top() == MIB)
    };
    assert_eq!(mark(&a), (true, false), "the live one's alone");
    {
        let _in = held.entered();
        assert_eq!(mark(&held), (true, true), "neither's");
    }
    drop(a_in);
    held.release();
    db.hold_seal_landing(false);
    drop((a, held, was, live));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the operation that replaced a form keeps by its own pin is not held,
/// however many sweeps come in it and whoever's; and what another pin keeps
/// is, from the next operation on, whether a sweep reads the list or finds
/// it all behind a pin that stands.
#[test]
fn forms_an_operation_replaced_are_held_by_others_alone() {
    let d = std::env::temp_dir().join(format!("supdb-next-own-op-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let own = db.shared.table_pool.3.clone();
    let of = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
    let both = || (of(&own.forms_kept), of(&own.forms_held));
    let retire = |db: &Db, bytes: usize| {
        let form = std::sync::Arc::new(Cached::Clean);
        let form = Box::new(CanonicalForm { form, bytes, at: 0 });
        db.r.retire_form(Box::into_raw(form));
    };
    let quiet = |db: &Db| db.shared.retired_forms.sweep(&db.shared.readers);
    // One operation's own, swept by it twice and by another thread's sweep.
    {
        let _op = db.op();
        retire(&db, 100);
        for _ in 0..3 {
            db.r.sweep_retired_forms();
            assert_eq!(both(), (100, 0));
        }
        quiet(&db);
        assert_eq!(both(), (100, 0));
    }
    quiet(&db);
    assert_eq!(both(), (0, 0), "gone with it");
    // Beside a reader's pin, which a sweep finds first by reading the list.
    let (a, b) = (db.reader().unwrap(), db.reader().unwrap());
    let a_in = a.entered();
    db.shared.readers.bump();
    {
        let _op = db.op();
        retire(&db, 100);
        db.r.sweep_retired_forms();
        assert_eq!(both(), (100, 0));
    }
    for (i, sum) in [(1, 110), (2, 130), (3, 160)] {
        let _op = db.op();
        let before = of(&own.forms_kept);
        retire(&db, 10 * i);
        let read = SWEPT_READ.with(|n| n.get());
        db.r.sweep_retired_forms();
        assert_eq!(both(), (sum, before), "operation {i}");
        db.r.sweep_retired_forms();
        quiet(&db);
        assert_eq!(both(), (sum, before), "operation {i}, again");
        assert_eq!(SWEPT_READ.with(|n| n.get()), read, "the premise: not read");
    }
    // No operation in progress: all of it is the reader's.
    quiet(&db);
    assert_eq!(both(), (160, 160));
    // A second reader's hold is what is left once the first has gone.
    {
        let _op = db.op();
        retire(&db, 1000);
        db.r.sweep_retired_forms();
    }
    let b_in = b.entered();
    db.shared.readers.bump();
    // Replaced by an operation that swept nothing, and so tagged at the
    // epoch the next is pinned at.
    {
        let _op = db.op();
        retire(&db, 7);
    }
    {
        let _op = db.op();
        retire(&db, 5);
        drop(a_in);
        let read = || SWEPT_READ.with(|n| n.get());
        let was = read();
        db.r.sweep_retired_forms();
        assert!(read() > was, "the premise: read");
        assert_eq!(both(), (12, 7), "what the second holds, and its own");
        let was = read();
        db.r.sweep_retired_forms();
        assert_eq!(read(), was, "the premise: not read");
        assert_eq!(both(), (12, 7), "again, with what has gone out of it");
    }
    drop(b_in);
    quiet(&db);
    assert_eq!(both(), (0, 0));
    drop((a, b));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The forms the builder ahead makes are in the store's count from where
/// they are made to where the writer's cache takes them, or the builder is
/// given up; and with that cache and the forms pins keep they are held to
/// the writer's one budget.
#[test]
fn a_builders_forms_are_counted_until_they_are_taken() {
    let d = std::env::temp_dir().join(format!("supdb-next-made-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    // Every partition's pages in memory, whatever the machine holds as the
    // test runs: a builder leaves out a partition whose pages are not.
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_records_resident(1.0);
    let opts = |budget| Options {
        zpages_inject: Some(inject.clone()),
        partition_bytes: Some(64 << 10),
        l0_trigger: 64,
        scan_cache_ahead: true,
        scan_cache_ahead_min_blocks: 0,
        ahead_in_core_scans_div: 0,
        scan_cache_bytes: budget,
        zpages: ZPages::Off,
        upkeep: Upkeep::Inline,
        ..Options::default()
    };
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    {
        let mut db = Db::create(&d, opts(0)).unwrap();
        for step in [1, 3] {
            for k in (0..20_000).step_by(step) {
                db.put(&key(k), &[7u8; 100]);
            }
            db.commit().unwrap();
            if step == 1 {
                db.flush().unwrap();
            } else {
                db.seal().unwrap();
            }
        }
        db.settle().unwrap();
        assert!(db.levels().1 > 0, "the premise: pieces over the partitions");
    }
    let at = AtomicOrdering::Relaxed;
    let made = |db: &Db| db.shared.own().forms_made.load(at);
    let ended = |db: &Db| {
        crate::bytes::wait_for("the builder's end", || {
            let a = db.r.fs().ahead.borrow();
            a.as_ref()
                .and_then(|a| a.handle.as_ref())
                .is_some_and(|h| h.is_finished())
        });
    };
    let scan = |db: &mut Db| assert_eq!(db.scan(&key(0), 3, |_, _| {}).unwrap(), 3);
    // The builder begun by a scan that is over before its first batch comes,
    // or the scan takes it.
    let begun = |db: &mut Db| {
        db.hold_ahead(true);
        scan(db);
        db.hold_ahead(false);
        ended(db);
    };
    let mut db = Db::open(&d, opts(1 << 30)).unwrap();
    db.hold_ahead(true);
    scan(&mut db);
    crate::bytes::wait_for("a batch in the builder's hand", || made(&db) > 0);
    db.hold_ahead(false);
    ended(&db);
    let (all, had) = (made(&db), db.shared.own().writers.load(at));
    assert!(all > 1 << 20, "the premise: {all} B made");
    assert_eq!(db.shared.own().by_owner()[10].1, all as u64);
    scan(&mut db);
    assert_eq!(made(&db), 0, "each taken");
    let took = db.shared.own().writers.load(at) - had;
    assert!(took.abs_diff(all) < all / 8, "{took} B taken of {all}");
    drop(db);

    // Given up with its forms in the queue.
    let mut db = Db::open(&d, opts(1 << 30)).unwrap();
    begun(&mut db);
    assert_eq!(made(&db), all, "the premise: as many");
    {
        let _op = db.op();
        db.r.stop_ahead();
    }
    assert_eq!(made(&db), 0, "dropped");
    drop(db);

    // Taken into a budget that holds them all and little more: none is of
    // the cache and of the forms being made at once, which would shed.
    let mut db = Db::open(&d, opts(had + all + all / 512)).unwrap();
    begun(&mut db);
    scan(&mut db);
    assert_eq!((made(&db), db.r.fs().sheds.get()), (0, 0));
    drop(db);

    // Under a budget a quarter of which a pin's forms take, or most the
    // cache.
    let budget = all / 2;
    for cached in [false, true] {
        let mut db = Db::open(&d, opts(budget)).unwrap();
        let own = db.shared.own();
        let taker: &AtomicUsize = if cached {
            &own.writers
        } else {
            &own.forms_held
        };
        let kept = budget - budget / 4;
        taker.fetch_add(kept, at);
        begun(&mut db);
        let own = db.shared.own();
        let pins = own.forms_held.load(at);
        assert_eq!(pins, if cached { 0 } else { kept }, "the premise: held");
        let pins = pins.min(budget / 4);
        let sum = made(&db) + pins + own.writers.load(at);
        assert!(made(&db) > 0, "the premise: some made");
        assert!(
            sum <= budget + all / 8,
            "{sum} B under a budget of {budget}"
        );
        let taker: &AtomicUsize = if cached {
            &own.writers
        } else {
            &own.forms_held
        };
        taker.fetch_sub(kept, at);
        drop(db);
    }

    // Under the writer's budget as it has grown: to `all`, less eight times
    // what the store's own fell by, and less what it was cut by.
    let mut db = Db::open(&d, opts(0)).unwrap();
    db.shared.auto_cache_bytes.store(all / 4, at);
    let fs = db.r.fs();
    fs.auto_grown.set(all);
    fs.auto_own.set(all / 4 + all / 32);
    fs.auto_cut.set(all / 4);
    db.r.grant_to(all);
    begun(&mut db);
    let sum = made(&db) + db.shared.own().writers.load(at);
    let over = sum as f64 / all as f64;
    assert!((0.5..0.625).contains(&over), "{sum} B made of {all}");
    drop(db);

    // A cut made while it is at work reaches it at its next batch, and what
    // it had made past that is dropped before the cache would shed for it.
    let mut db = Db::open(&d, opts(0)).unwrap();
    db.shared.auto_cache_bytes.store(all / 8, at);
    let fs = db.r.fs();
    fs.auto_grown.set(2 * all);
    fs.auto_own.set(all / 8);
    db.r.grant_to(2 * all);
    db.hold_ahead(true);
    scan(&mut db);
    crate::bytes::wait_for("a batch in the builder's hand", || made(&db) > 0);
    db.r.hold_grown(&zselect::Budget::of(1 << 30, 4 << 30, None));
    assert_eq!(db.r.whole_budget(), all / 8, "the premise: cut");
    db.hold_ahead(false);
    ended(&db);
    let after = made(&db);
    assert!(after < all / 2, "{after} B after the cut, of {all}");
    drop(db);

    let mut db = Db::open(&d, opts(0)).unwrap();
    db.shared.auto_cache_bytes.store(all / 8, at);
    let fs = db.r.fs();
    fs.auto_grown.set(2 * all + (64 << 20));
    fs.auto_own.set(all / 8);
    db.r.grant_to(2 * all);
    begun(&mut db);
    assert!(made(&db) > all / 2, "the premise: made and not taken");
    let cached = db.shared.own().writers.load(at);
    assert!(0 < cached && cached <= all / 8, "the premise: {cached} B");
    let (was, promised) = (made(&db), db.shared.own().unfilled());
    let anon = (1000 << 20) - promised;
    db.r.hold_grown(&zselect::Budget::of(1 << 30, anon as u64, None));
    assert_eq!(db.r.fs().auto_cut.get(), 40 << 20, "the premise: cut");
    assert_eq!(made(&db), was, "a cut of what nobody holds");
    db.r.hold_grown(&zselect::Budget::of(1 << 30, 4 << 30, None));
    assert_eq!(made(&db), 0, "dropped");
    assert!(db.r.cache_budget() >= cached, "nothing to shed");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A freeze carries no claim the forms were not published for: with no handle
/// to publish for the writer leaves its blocks unpublished, and a state that
/// called itself whole over them would have a reader take each for clean.
#[test]
fn a_freeze_with_forms_unpublished_carries_no_claim() {
    let d = std::env::temp_dir().join(format!("supdb-next-unclaimed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        freeze_settles: true,
        forms_from_reader_scans: 0,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..1000 {
        db.put(format!("k{k:05}").as_bytes(), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    scan_and_commit(&mut db);
    assert!(db.r.fs().dirty_any.get(), "the premise: a form unpublished");
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert_eq!(db.frozen_tables(), 1, "the premise: a freeze");
    let whole = {
        let _in = db.r.entered();
        db.r.state().forms_complete.load(AtomicOrdering::Acquire)
    };
    assert!(!whole, "the state vouches for what nobody published");
    db.hold_seal_landing(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A partition whose bounds do not read is counted, and one that reads is
/// not: a state is given more blocks than its partition has records for,
/// under a key above them all, so that a block's first record is none.
#[cfg(debug_assertions)]
#[test]
fn a_partition_the_check_cannot_read_is_counted() {
    let (d, mut db, h) = whole_tables("unread");
    db.put(b"z", b"above every record");
    db.commit().unwrap();
    let _in = db.r.entered();
    let fresh = std::sync::Arc::new(db.fresh_table().unwrap());
    let mut st = Db::frozen_over(db.r.state(), &fresh, None);
    db.r.fs().scan_keys.borrow_mut().take();
    let unread = || db.r.fs().unchecked.get();
    let more = st.forms[0].len() + 1;
    st.forms[0] = (0..more).map(|_| Default::default()).collect();
    db.r.check_empty_slots(&st, 0);
    assert_eq!(unread(), 1, "the partition was passed over");
    st.forms = Reader::forms_for(&st.segs);
    let said = caught(|| db.r.check_empty_slots(&st, 0));
    assert!(said.contains("nothing published"), "{said}");
    assert_eq!(unread(), 1, "one that reads is held to its keys");
    drop((_in, st));
    drop((h, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A claim a state takes from the one it replaced is checked where it is
/// taken: at a freeze that carries the forms, and at a direct run's start.
/// The tables carried without a snapshot are held to one of the check's own.
#[cfg(debug_assertions)]
#[test]
fn a_claim_carried_is_checked_where_it_is_carried() {
    for freeze in [true, false] {
        let d = std::env::temp_dir().join(format!(
            "supdb-next-carried-{freeze}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            upkeep: Upkeep::Inline,
            scan_cache_ahead: false,
            freeze_settles: true,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts).unwrap();
        for k in 0..1000 {
            db.put(format!("k{k:05}").as_bytes(), b"old");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let h = db.reader().unwrap();
        // The forms are published for a handle that scans.
        h.scan(b"", 1, |_: &[u8], _: &[u8]| ()).unwrap();
        scan_and_commit(&mut db);
        // The table frozen stays: a landing between would publish as well,
        // and leave the carry to the next look at the log.
        db.hold_seal_landing(true);
        if !freeze {
            db.seal().unwrap();
        }
        {
            let _in = db.r.entered();
            unpublish(db.r.state());
        }
        let said = caught(|| match freeze {
            true => db.seal().unwrap(),
            false => db.append(b"z", b"above"),
        });
        assert!(said.contains("nothing published"), "{freeze}: {said}");
        assert_eq!(db.r.fs().unchecked.get(), 0, "{freeze}: checked");
        db.hold_seal_landing(false);
        // Not closed: the writer stopped inside its own publish.
        std::mem::forget((h, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The checks on an empty slot fire on what they are for: a block whose keys
/// a complete table's state publishes nothing for (`check_empty_slots`), and
/// a block called clean by a table without its bounds
/// (`BlockTable::overlaid`). Both are a checked build's alone.
#[cfg(debug_assertions)]
#[test]
fn an_empty_slot_over_keys_fails_the_check() {
    let (d, db, h) = whole_tables("unvouched");
    let _in = db.r.entered();
    let st = db.r.state();
    db.r.check_published(st, 0);
    let slot = &st.forms[0][500 / CACHE_BLOCK];
    let was = slot.swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
    assert!(!was.is_null(), "the premise: the block's form");
    let said = caught(|| db.r.check_published(st, 0));
    slot.store(was, AtomicOrdering::Release);
    assert!(said.contains("nothing published"), "{said}");
    {
        let tables = db.r.fs().tables.borrow();
        let mut held = tables[0].borrow_mut();
        let t = held.as_mut().unwrap();
        t.snap_at = std::cell::OnceCell::new();
        let t = &*t;
        let said = caught(|| assert!(!t.overlaid(0)));
        assert!(said.contains("without the bounds"), "{said}");
    }
    drop(_in);
    drop((h, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// `BuildCtx::copy_from_deltas`'s: the copy it is about to return, and the
/// room its buffers have past that of buffers made for what they hold, whose
/// blocks are of the pool's lengths.
pub(super) fn copied_from_deltas(fit: bool, blk: &CachedBlock) {
    fn slack<T: Copy>(b: &FormBuf<T>) -> usize {
        let made = b.beside::<T>(b.len()).capacity();
        (b.capacity() - made) * std::mem::size_of::<T>()
    }
    let slack = slack(&blk.keys) + slack(&blk.vals) + slack(&blk.ents);
    DELTA_COPIES.with(|c| c.borrow_mut().push((fit, slack)));
}

/// A copy made from a sparse form's deltas, where the forms are kept to
/// fit (`Options::forms_to_fit`), is fitted: its buffers hold no room
/// past what they hold. In a whole run a copy was asked to fit only
/// where the store's bound or a shortage of memory made the forms fit.
#[test]
fn a_copy_from_deltas_where_forms_fit_holds_no_room() {
    let d = std::env::temp_dir().join(format!("supdb-next-race-held-fit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        scan_block_cache: true,
        upkeep: Upkeep::Inline,
        forms_to_fit: true,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    for k in (0..1200).step_by(3) {
        db.append(&key(k), format!("p{k}").as_bytes());
    }
    db.commit().unwrap();
    // The keys in their partitions, whose blocks are what a scan builds.
    db.flush().unwrap();
    db.settle().unwrap();
    DELTA_COPIES.with(|c| c.borrow_mut().clear());
    let before = db.forms_events()[13];
    for off in [0u32, 3, 6, 9, 12] {
        for k in (off..1200).step_by(15) {
            db.append(&key(k), format!("u{k}").as_bytes());
            if k % 45 == off {
                db.append(&key(k), format!("v{k}").as_bytes());
            }
            if k % 75 == off {
                db.append(&key(k + 1), b"new");
            }
        }
        db.commit().unwrap();
        db.scan(&key(0), usize::MAX, |_, _| ()).unwrap();
    }
    assert!(
        db.forms_events()[13] > before,
        "premise: dense forms were converted from their own deltas"
    );
    let copies = DELTA_COPIES.with(|c| c.borrow().clone());
    assert!(
        !copies.is_empty() && copies.iter().all(|&(fit, _)| fit),
        "premise: the copies made here, each asked to fit: {copies:?}"
    );
    assert!(
        copies.iter().all(|&(_, slack)| slack == 0),
        "a copy kept to fit holds room past what it holds: {copies:?}"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// `IdCache::put`'s: the hook set on this thread, once, between the
/// read of the head and the swap.
pub(super) fn id_cache_before_swap() {
    if let Some(f) = ID_CACHE_SWAP.with(|c| c.take()) {
        f();
    }
}

/// Where `Lend::take_back` stands when it calls the hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TakeAt {
    /// The word read, before the swap that takes the upkeep.
    Read,
    /// A pass in flight, before the ask that the thread stop.
    Ask,
    /// The ask found the pass still in flight: before the park.
    Park,
    /// `Db::hold_within`'s wait over, before it says that it waits no more.
    Paced,
}

/// `Lend::take_back`'s: the hook set on this thread, taken out while
/// it runs so that nothing it calls reaches it again.
pub(super) fn lend_seam(lend: &Lend, at: TakeAt) {
    let Some(mut f) = LEND_SEAM.with(|c| c.borrow_mut().take()) else {
        return;
    };
    f(lend, at);
    LEND_SEAM.with(|c| *c.borrow_mut() = Some(f));
}

fn with_lend_seam<R>(f: impl FnMut(&Lend, TakeAt) + 'static, body: impl FnOnce() -> R) -> R {
    LEND_SEAM.with(|c| *c.borrow_mut() = Some(Box::new(f)));
    let r = body();
    LEND_SEAM.with(|c| *c.borrow_mut() = None);
    r
}

/// `f` on a thread of its own, its answer or its panic, and a panic of
/// the test's own where it has not ended in a minute: a swap or a take
/// back that loops for good is a failure with an end.
fn ends<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(60)) {
        Ok(Ok(v)) => v,
        Ok(Err(p)) => std::panic::resume_unwind(p),
        Err(_) => panic!("{what}: still waiting a minute on"),
    }
}

fn to() -> UpkeepTo {
    UpkeepTo {
        gen: 1,
        log: 0,
        len: 0,
        wm: 0,
        force: false,
        lent: 0,
        big: 0,
        lives: 0,
    }
}

/// Two puts of one cache that read the same head: the second lands
/// between the first's read and its swap, the first's swap fails and
/// is made again over the head that stands, and both entries are
/// found. With the failed swap's head not taken again (`Err(now)`
/// dropped), the first's node points past the second's and the second
/// is lost, which the read of it here says.
#[test]
fn a_put_whose_swap_another_put_beat_puts_over_the_head_that_stands() {
    ends("the put another put beat", put_beaten);
}

fn put_beaten() {
    let cache: &'static IdCache<u32> = Box::leak(Box::default());
    cache.put(1, std::sync::Arc::new(10));
    let beaten = std::rc::Rc::new(Cell::new(false));
    let b = beaten.clone();
    ID_CACHE_SWAP.with(|c| {
        c.set(Some(Box::new(move || {
            cache.put(2, std::sync::Arc::new(20));
            b.set(true);
        })))
    });
    cache.put(3, std::sync::Arc::new(30));
    assert!(beaten.get(), "premise: the second put came between");
    let mut ids = Vec::new();
    let mut p = cache.head.load(AtomicOrdering::Acquire);
    while !p.is_null() {
        // SAFETY: the cache's, published whole.
        let n = unsafe { &*p };
        ids.push(n.id);
        p = n.next;
    }
    assert_eq!(ids, vec![3, 2, 1], "every put stands, the last first");
    for (id, v) in [(1, 10), (2, 20), (3, 30)] {
        assert_eq!(cache.get(id).map(|a| *a), Some(v), "id {id}");
    }
}

/// The writer's take back of a lent upkeep, at each place the thread
/// can move under it, the thread's moves made by the seam:
///
/// - the thread goes to sleep between the writer's read of the word and
///   its swap: the swap fails, is made again over the word that stands,
///   and keeps the sleep for the lend after;
/// - the thread's pass ends between the writer's read and its ask: the
///   ask finds no pass and the writer takes the upkeep without a park;
/// - the pass is still in flight at the ask: the writer parks until the
///   pass puts the upkeep back and wakes it.
///
/// The places reached are the hook's account, and a wait is counted
/// where the writer met a pass.
#[test]
fn a_take_back_holds_each_move_the_thread_makes_under_it() {
    ends("the take backs", take_backs);
}

fn take_backs() {
    // The sleep between the read and the swap.
    let lend = Lend::default();
    lend.lend(FormsState::new(), to());
    let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
    let s = seen.clone();
    let fs = with_lend_seam(
        move |l, at| {
            s.borrow_mut().push(at);
            if s.borrow().len() == 1 {
                l.state.fetch_or(LEND_ASLEEP, AtomicOrdering::AcqRel);
            }
        },
        || lend.take_back().0,
    );
    drop(fs);
    assert_eq!(
        *seen.borrow(),
        vec![TakeAt::Read, TakeAt::Read],
        "the swap failed once and was made again"
    );
    assert_eq!(
        lend.state.load(AtomicOrdering::Acquire),
        LEND_ASLEEP,
        "the word clear but for the sleep, kept for the lend after"
    );
    assert_eq!(lend.waits.load(AtomicOrdering::Relaxed), 0);

    // The pass ends between the read and the ask.
    let lend = std::rc::Rc::new(Lend::default());
    lend.lend(FormsState::new(), to());
    let (out, _) = lend.take_out().expect("premise: the thread takes it out");
    let out = Cell::new(Some(out));
    let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
    let s = seen.clone();
    let fs = with_lend_seam(
        move |l, at| {
            s.borrow_mut().push(at);
            if at == TakeAt::Ask {
                l.put_back(out.take(), None);
            }
        },
        || lend.take_back().0,
    );
    drop(fs);
    assert_eq!(
        *seen.borrow(),
        vec![TakeAt::Read, TakeAt::Ask, TakeAt::Read],
        "the ask found the pass over and took the upkeep without a park"
    );
    assert_eq!(lend.state.load(AtomicOrdering::Acquire), 0);
    assert_eq!(
        lend.waits.load(AtomicOrdering::Relaxed),
        1,
        "a wait counted"
    );

    // The pass still in flight at the ask: put back from another
    // thread once the ask is made, which the ask itself found busy, so
    // the writer parks whenever the put back comes.
    let lend: &'static Lend = Box::leak(Box::default());
    lend.lend(FormsState::new(), to());
    let (out, _) = lend.take_out().expect("premise: the thread takes it out");
    struct SendFs(FormsState);
    // SAFETY: the upkeep crosses to the thread that puts it back, as
    // the store's own hand-over makes it cross (`Lend`).
    unsafe impl Send for SendFs {}
    let out = SendFs(out);
    let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
    let s = seen.clone();
    let fs = with_lend_seam(
        move |_, at| s.borrow_mut().push(at),
        || {
            let h = std::thread::spawn(move || {
                let out = out;
                crate::bytes::wait_for("the writer waits on the pass", || {
                    lend.state.load(AtomicOrdering::Acquire) & LEND_WANT != 0
                });
                lend.put_back(Some(out.0), None);
            });
            let (fs, _) = lend.take_back();
            h.join().unwrap();
            fs
        },
    );
    drop(fs);
    assert_eq!(
        seen.borrow()[..3],
        [TakeAt::Read, TakeAt::Ask, TakeAt::Park],
        "the ask met the pass and the writer parked"
    );
    assert_eq!(lend.state.load(AtomicOrdering::Acquire), 0);
    assert_eq!(lend.waits.load(AtomicOrdering::Relaxed), 1);
}

/// The builder ahead's keys settled in each order a key filed since the
/// last settle can stand against the run settled before: below every
/// key there, between two, equal to one -- a key written again after an
/// install, filed at its new place, which the settle keeps over the old
/// -- and past every one; a key filed twice since folded to one. Held
/// here on the keys themselves, where a whole run's builder reached the
/// one key written again only where a commit fell after its install.
#[test]
fn a_settle_keeps_each_key_once_at_its_newest_filing() {
    let mut since = Since::default();
    let file = |since: &mut Since, k: &[u8]| {
        let at = since.keys.len() as u32;
        since.keys.extend_from_slice(k);
        since.fresh.push((at, k.len() as u32));
        (at, k.len() as u32)
    };
    let b = file(&mut since, b"b");
    let d = file(&mut since, b"d");
    since.settle();
    assert_eq!(since.sorted, vec![b, d], "premise: a settled run");
    assert!(since.fresh.is_empty());
    let a = file(&mut since, b"a");
    let d2 = file(&mut since, b"d");
    let c = file(&mut since, b"c");
    let e = file(&mut since, b"e");
    let e2 = file(&mut since, b"e");
    since.settle();
    let keys: Vec<&[u8]> = since.sorted.iter().map(|&x| since.key(x)).collect();
    assert_eq!(
        keys,
        vec![&b"a"[..], b"b", b"c", b"d", b"e"],
        "each key once, in order"
    );
    assert_eq!(since.sorted[0], a);
    assert_eq!(since.sorted[1], b, "a key not filed again keeps its place");
    assert_eq!(since.sorted[2], c);
    assert_eq!(
        since.sorted[3], d2,
        "the key filed again is its newest filing"
    );
    assert!(
        since.sorted[4] == e || since.sorted[4] == e2,
        "a key filed twice since is one"
    );
    // Settled again with nothing filed, the run stands.
    let before = since.sorted.clone();
    since.settle();
    assert_eq!(since.sorted, before);
}

/// The layered read-modify-write of a table that recycles what a put
/// replaces, through a handle's readers as `Reader::rmw` calls it: the
/// chain the put replaced, one put over its tombstone, is retired for
/// reuse by the writer that replaced it. In a whole run only a
/// handle's rmw the lean path declined came here, which a schedule
/// decided; here the table that does not rewrite in place is called
/// directly. With the retire taken out, nothing is kept, which the
/// count of retired ranges says.
#[test]
fn a_layered_rmw_over_a_recycling_table_retires_the_chain_it_replaced() {
    let m = MemTable::new_shared(
        BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        },
        1 << 20,
        0,
        true,
        true,
        false,
        false,
        false,
        false,
    )
    .unwrap();
    let st = m.shared.as_deref().unwrap();
    assert!(
        st.recycles && !m.rewrites,
        "premise: the table this path is for"
    );
    let rd = Readers::new(false);
    let mut l = TableLocal::default();
    let k = b"the key".to_vec();
    let h = m.hash(&k);
    assert!(m
        .write_shared(&mut l, Some(&rd), h, &k, SharedWrite::Put(b"first"))
        .unwrap());
    assert!(
        l.retired.is_empty(),
        "premise: the first put replaced nothing"
    );
    let mut given = Vec::new();
    let mut old = super::OldValues::new();
    let done = m.rmw_shared(&mut l, Some(&rd), h, &k, b"second, longer", &mut old);
    assert!(matches!(done, SharedRmw::Whole(true)));
    old.give(&mut |v| given.push(v.to_vec()));
    assert_eq!(given, vec![b"first".to_vec()]);
    assert_eq!(
        l.retired.len(),
        1,
        "the replaced chain retired by the writer that replaced it"
    );
}

/// A shared read-modify-write of a key the table lacks is the spread
/// path's (the read takes sources past the live table), and one whose
/// new value finds no room in a full table is refused whole, the key's
/// old value standing. Both are decided by what the table holds, which
/// a whole run reached by whichever writes came first.
#[test]
fn a_shared_rmw_of_a_key_the_table_lacks_spreads_and_a_full_tables_refuses() {
    let m = MemTable::new_shared(
        BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        },
        1 << 20,
        0,
        true,
        true,
        false,
        false,
        false,
        false,
    )
    .unwrap();
    let st = m.shared.as_deref().unwrap();
    assert!(
        st.recycles && !m.rewrites,
        "premise: the table this path is for"
    );
    let rd = Readers::new(false);
    let mut l = TableLocal::default();
    let absent = b"a key never written".to_vec();
    let mut old = super::OldValues::new();
    let done = m.rmw_shared(&mut l, Some(&rd), m.hash(&absent), &absent, b"v", &mut old);
    assert!(matches!(done, SharedRmw::Spread), "the key the table lacks");
    assert_eq!(old.n, 0, "nothing read for it");
    // A key with a value, then the table filled until it refuses.
    let k = b"the key".to_vec();
    let h = m.hash(&k);
    assert!(m
        .write_shared(&mut l, Some(&rd), h, &k, SharedWrite::Put(b"old"))
        .unwrap());
    let big = vec![7u8; 64 << 10];
    let mut filled = 0u32;
    loop {
        let f = format!("fill-{filled:06}").into_bytes();
        if !m
            .write_shared(&mut l, Some(&rd), m.hash(&f), &f, SharedWrite::Put(&big))
            .unwrap()
        {
            break;
        }
        filled += 1;
        assert!(filled < 1 << 12, "the table never filled");
    }
    assert!(
        filled > 0,
        "premise: the table took writes before it filled"
    );
    let mut old = super::OldValues::new();
    let done = m.rmw_shared(&mut l, Some(&rd), h, &k, &big, &mut old);
    assert!(
        matches!(done, SharedRmw::Whole(false)),
        "a full table refuses the new value"
    );
}

/// The builder ahead's install at a scan that finds the builder ended
/// and nobody having joined it: the channel drained to its end, the
/// builder joined by the install, its keys since given up, and the
/// builder marked done. In a whole run the install met the ended
/// builder unjoined only where its thread had ended before the scan
/// and no settle came between; here the builder is held while the scan
/// that starts it runs, and the scan after waits for the thread's end.
/// Its forms are installed with the keys written since spliced in,
/// which the reads after say.
#[test]
fn an_install_that_finds_the_builder_ended_joins_it() {
    builder_joined("ahead", false, Options::default());
}

/// The same under a cipher, where a checked build asks of each join of the
/// builder, the install's and the stop's, whether it holds anything of the
/// cache the builder may be resting for.
#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_join_of_the_builder_holds_nothing_of_the_cache() {
    for (name, stops) in [("ahead-sealed", false), ("ahead-stopped", true)] {
        let encryption = crate::db::Encryption::Cipher(vault::tests::cipher(9));
        let base = Options {
            encryption,
            ..Options::default()
        };
        builder_joined(name, stops, base);
    }
}

fn builder_joined(name: &str, stops: bool, base: Options) {
    let d = std::env::temp_dir().join(format!(
        "supdb-next-race-held-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: true,
        scan_cache_ahead_min_blocks: 0,
        ahead_in_core_scans_div: 0,
        // No upkeep thread: a pass of its in the window between the
        // builder's end and the look stopped or installed the builder
        // first, and the window is the test's alone.
        upkeep: Upkeep::Inline,
        zpages: ZPages::Auto,
        ..base
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    for k in (0..1200).step_by(3) {
        db.append(&key(k), b"p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for k in (0..1200).step_by(3) {
        db.append(&key(k), b"r1");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let installed0 = db.forms_events()[4];
    let started0 = db.forms_events()[2];
    db.hold_ahead(true);
    db.scan(&key(0), 3, |_, _| ()).unwrap();
    assert_eq!(
        db.forms_events()[2],
        started0 + 1,
        "premise: the scan started a builder"
    );
    {
        db.take_back_upkeep();
        let ahead = db.r.fs().ahead.borrow();
        let a = ahead.as_ref().expect("the builder the scan started");
        assert!(
            !a.done.get() && a.handle.as_ref().is_some_and(|h| !h.is_finished()),
            "premise: the builder still runs as its scan returns"
        );
    }
    assert_eq!(
        db.forms_events()[4],
        installed0,
        "premise: the scan that started the builder installed nothing"
    );
    if stops {
        // The builder stands in the hold with its first forms: one that has
        // not pinned its state yet ends by itself once the state moves on.
        crate::bytes::wait_for("the builder in its hold", || {
            db.shared.ahead_stands.load(AtomicOrdering::Acquire)
        });
        // The scan of a state after its own, which finds it running, stops
        // it for one of that state's.
        let stopped = db.forms_events()[3];
        db.append(&key(1), b"last");
        db.commit().unwrap();
        db.flush().unwrap();
        db.scan(&key(0), 3, |_, _| ()).unwrap();
        assert!(db.forms_events()[3] > stopped, "stopped while it ran");
        db.hold_ahead(false);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        return;
    }
    db.hold_ahead(false);
    let ended =
        || {
            db.take_back_upkeep();
            db.r.fs().ahead.borrow().as_ref().is_some_and(|a| {
                !a.done.get() && a.handle.as_ref().is_some_and(|h| h.is_finished())
            })
        };
    crate::bytes::wait_for_with(ended, || {
        db.take_back_upkeep();
        let ahead = db.r.fs().ahead.borrow();
        format!(
            "the builder's thread ended, unjoined: {}",
            match ahead.as_ref() {
                None => "no builder ahead".to_string(),
                Some(a) => format!(
                    "done {}, handle {}",
                    a.done.get(),
                    match &a.handle {
                        None => "joined",
                        Some(h) if h.is_finished() => "finished",
                        Some(_) => "running",
                    }
                ),
            }
        )
    });
    for k in (1..1200).step_by(50) {
        db.append(&key(k), b"since");
    }
    db.commit().unwrap();
    db.scan(&key(0), 3, |_, _| ()).unwrap();
    {
        db.take_back_upkeep();
        let ahead = db.r.fs().ahead.borrow();
        let a = ahead.as_ref().expect("the builder stays, as the mark");
        assert!(a.done.get(), "the install met the channel's end");
        assert!(a.handle.is_none(), "and joined the builder");
        assert!(a.since.borrow().is_empty(), "the keys since given up");
    }
    assert!(
        db.forms_events()[4] > installed0,
        "forms installed from the builder"
    );
    for k in (1..1200).step_by(50) {
        let mut got = Vec::new();
        db.read_all(&key(k), |v| got.push(v.to_vec())).unwrap();
        assert_eq!(
            got.last().map(|v| v.as_slice()),
            Some(&b"since"[..]),
            "key {k}"
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A look at the memory stands for a period in a store, and for no ask in
/// one that is counted (`Options::idle_sleep` off): the room the fills
/// have, and the budget a cache has grown to, with the records' place in it
/// and without.
#[test]
fn a_counted_store_looks_at_its_memory_at_every_ask() {
    const MIB: usize = 1 << 20;
    for counted in [false, true] {
        let d = std::env::temp_dir().join(format!("supdb-next-looks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            upkeep: Upkeep::Inline,
            scan_cache_ahead: false,
            memory_budget: Some(512 * MIB as u64),
            zpages: ZPages::Off,
            idle_sleep: !counted,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts).unwrap();
        db.put(b"k", b"v");
        db.commit().unwrap();
        let op = db.op();
        let (r, fs) = (&db.r, db.r.fs());
        let mut room = fs.settle_room.get();
        (room.checked, room.room) = (None, false);
        fs.settle_room.set(room);
        assert!(r.settle_room(), "looked, with room");
        let again = fs.settle_room.get().checked.is_none();
        assert_eq!(again, counted, "the fills' room");
        let own = db.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        fs.auto_own.set(own);
        fs.auto_grown.set(own + MIB);
        for credit in [false, true] {
            fs.auto_credit.set(credit);
            db.shared
                .copies_stand
                .fetch_add(usize::from(credit) as _, AtomicOrdering::Relaxed);
            db.shared.points_far.store(true, AtomicOrdering::Release);
            fs.credit_looked.set(None);
            r.hold_budget_look();
            let again = fs.credit_looked.get().is_none();
            assert_eq!(again, counted, "the budget grown, credit {credit}");
        }
        drop(op);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
