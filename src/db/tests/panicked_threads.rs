use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// A thread of the store's that panicked: whoever joins it hears it, once
/// nothing else of the store runs, and what it left half done is read by
/// nobody.
fn scratch(name: &str) -> PathBuf {
    let d = crate::scratch::path(&format!("panicked-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn key(i: u32) -> Vec<u8> {
    format!("k{i:05}").into_bytes()
}

const KEYS: u32 = 4000;

/// A store of partitions with its keys in them and its segment work and
/// upkeep on their threads.
fn store(d: &Path) -> Db {
    let opts = Options {
        publish_in_background: true,
        upkeep: Upkeep::Background(1),
        direct_ingest: false,
        // A builder ahead over a store of any size.
        scan_cache_ahead_min_blocks: 0,
        ahead_in_core_scans_div: 0,
        ..Options::default()
    };
    let mut db = Db::create(d, opts).unwrap();
    for i in 0..KEYS {
        db.put(&key(i), format!("first-{i}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db
}

fn panics(db: &Db, bit: u8) {
    db.shared.panics.fetch_or(bit, AtomicOrdering::AcqRel);
}

fn threads(sh: &Shared) -> usize {
    sh.life.jobs.load(AtomicOrdering::SeqCst)
}

fn kept(sh: &Shared) -> bool {
    !sh.upkeep.panic.load(AtomicOrdering::Acquire).is_null()
}

fn said(r: std::thread::Result<()>) -> String {
    let p = r.expect_err("the panic is raised");
    let words = p.downcast_ref::<&str>().map(|s| s.to_string());
    words
        .or_else(|| p.downcast_ref::<String>().cloned())
        .expect("its words")
}

/// A panic on a thread the store makes is known for a store's, by the name
/// the system has for it, in a scope or out of one.
#[test]
fn a_thread_of_the_stores_is_known_by_its_name() {
    let known = || {
        let on = super::panics::on();
        assert!(super::panics::fails(
            on.as_deref(),
            "a check of the store's"
        ));
        on.unwrap()
    };
    assert_eq!(
        thread_named("supdb-merge")
            .spawn(known)
            .unwrap()
            .join()
            .unwrap(),
        "supdb-merge"
    );
    std::thread::scope(|s| {
        let t = thread_named("supdb-open").spawn_scoped(s, known).unwrap();
        assert_eq!(t.join().unwrap(), "supdb-open");
    });
    let here = super::panics::on();
    assert!(!super::panics::fails(
        here.as_deref(),
        "a check of the test's"
    ));
}

/// `f` with an end: a store that waits for good on a thread that is gone
/// fails the test.
fn ends<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(std::time::Duration::from_secs(40)) {
        Ok(v) => {
            h.join().unwrap();
            v
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("{what}: never ended"),
        Err(_) => std::panic::resume_unwind(h.join().unwrap_err()),
    }
}

/// A commit whose pass panics, with nothing of the writer's that takes the
/// upkeep home after the commit that lent it. The upkeep is taken home
/// before the panic is asked for: a pass an earlier commit lent, still in
/// flight, would take it, and the put or the commit here raise it. The
/// pass's thread has ended when this returns: a commit that finds it still
/// there posts to it and raises nothing.
fn pass_panics(db: &mut Db) {
    db.take_back_upkeep();
    assert!(db.fs_home(), "premise: the upkeep is home");
    panics(db, PANIC_PASS);
    db.put(&key(1), b"lent");
    db.commit().unwrap();
    let sh = db.shared.clone();
    let thread = db.upkeeper.as_ref().and_then(|u| u.handle.as_ref());
    let thread = thread.expect("premise: the upkeep has a thread");
    crate::bytes::wait_for("the pass's panic kept, and its thread's end", || {
        kept(&sh) && thread.is_finished()
    });
}

/// A grant of the raw records' place that the pass which panicked held for
/// the writer goes with the upkeep it was kept in.
#[test]
fn a_panicked_passes_grant_is_not_left_standing() {
    let d = scratch("grant");
    let mut db = store(&d);
    db.take_back_upkeep();
    {
        let _in = db.r.entered();
        assert!(db.r.grant_copies(1 << 30, 4096), "premise: a grant");
    }
    let stand = |db: &Db| db.shared.copies_stand.load(AtomicOrdering::Acquire);
    let unfilled = |db: &Db| db.shared.own().unfilled();
    pass_panics(&mut db);
    assert_eq!(stand(&db), 1, "premise: the grant stands at the panic");
    assert!(unfilled(&db) > 0, "premise: and is not filled");
    said(catch_unwind(AssertUnwindSafe(|| db.take_back_upkeep())));
    assert_eq!(stand(&db), 0, "after the upkeep is given up");
    assert_eq!(unfilled(&db), 0, "nor what it lacked");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A drop joins every thread of the store's before it raises the panic of
/// the upkeep's pass or of the builder ahead, here with a seal in flight:
/// raised first, it left the segment work and the seal writing the
/// directory with the lock given up.
#[test]
fn a_drop_raises_a_threads_panic_once_everything_is_joined() {
    for bit in [PANIC_PASS, PANIC_AHEAD] {
        let d = scratch(&format!("drop-{bit}"));
        let mut db = store(&d);
        db.hold_seal_landing(true);
        db.put(&key(0), b"sealed");
        db.commit().unwrap();
        db.seal().unwrap();
        if bit == PANIC_PASS {
            pass_panics(&mut db);
        } else {
            panics(&db, bit);
            let _op = db.op();
            db.start_ahead();
            let sh = db.shared.clone();
            crate::bytes::wait_for("the builder's panic", || {
                sh.panics.load(AtomicOrdering::Acquire) == 0
            });
        }
        let sh = db.shared.clone();
        assert!(threads(&sh) > 1, "premise: threads in flight");
        let r = catch_unwind(AssertUnwindSafe(|| drop(db)));
        assert_eq!(threads(&sh), 0, "threads past the drop, bit {bit}");
        assert!(said(r).contains("a test's panic"), "bit {bit}");
        let db = Db::open(&d, Options::default()).unwrap();
        let mut got = Vec::new();
        db.read_all(&key(0), |v| got.push(v.to_vec())).unwrap();
        assert_eq!(got, [b"sealed".to_vec()]);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store dropped by another panic's unwind joins everything too, and
/// does not abort the process over a thread's.
#[test]
fn a_drop_beside_another_panic_raises_none() {
    let d = scratch("beside");
    let mut db = store(&d);
    pass_panics(&mut db);
    let sh = db.shared.clone();
    let r = catch_unwind(AssertUnwindSafe(move || {
        let _db = db;
        panic!("the caller's own");
    }));
    assert_eq!(threads(&sh), 0);
    assert_eq!(said(r), "the caller's own");
    let _ = std::fs::remove_dir_all(&d);
}

/// A pass that panics is the upkeep thread's last, its panic is raised by
/// the writer's next call that takes the upkeep home, once, and a caller
/// that caught it goes on: the commits after file their own, and a settle
/// ends.
#[test]
fn a_store_goes_on_past_a_caught_panic_of_its_upkeep() {
    ends("the store", || {
        let d = scratch("caught");
        let mut db = store(&d);
        pass_panics(&mut db);
        let sh = db.shared.clone();
        let begun = sh.upkeep.begun.load(AtomicOrdering::Relaxed);
        let r = catch_unwind(AssertUnwindSafe(|| {
            db.put(&key(2), b"beside");
            db.commit().unwrap();
        }));
        assert!(said(r).contains("a test's panic"));
        for i in 0..20u32 {
            db.put(&key(3), format!("after-{i}").as_bytes());
            db.commit().unwrap();
        }
        db.settle().unwrap();
        assert_eq!(
            sh.upkeep.begun.load(AtomicOrdering::Relaxed),
            begun,
            "a pass after the one that panicked"
        );
        let mut got = Vec::new();
        db.read_all(&key(3), |v| got.push(v.to_vec())).unwrap();
        assert_eq!(got, [b"after-19".to_vec()]);
        drop(db);
        assert_eq!(threads(&sh), 0);
        let _ = std::fs::remove_dir_all(&d);
    })
}

/// The forms a pass that panicked left are out of what the store counts its
/// writer's cache to hold, which is what the cache holds after.
#[test]
fn a_caught_panic_of_a_pass_leaves_the_caches_count_true() {
    ends("the store", || {
        let d = scratch("counted");
        let mut db = store(&d);
        let sh = db.shared.clone();
        let counted = || sh.own().writers.load(AtomicOrdering::Relaxed);
        let write = |db: &mut Db, by: &[u8]| {
            for i in (0..KEYS).step_by(7) {
                db.put(&key(i), by);
            }
            db.commit().unwrap();
            assert_eq!(db.scan(b"", usize::MAX, |_, _| ()).unwrap(), KEYS as usize);
        };
        write(&mut db, b"over");
        let was = counted();
        assert!(was > 0, "a cache for the pass to leave");
        pass_panics(&mut db);
        let r = catch_unwind(AssertUnwindSafe(|| write(&mut db, b"beside")));
        assert!(said(r).contains("a test's panic"));
        write(&mut db, b"after");
        let held = db.block_cache_bytes();
        assert!(held > 0, "a cache built again");
        assert_eq!(counted(), held);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    })
}

/// The upkeep that takes the place of one a pass left is bound to nothing,
/// and the store says of its writer's cache what that says.
#[test]
fn a_caught_panic_of_a_pass_leaves_no_cache_said_to_be_bound() {
    ends("the store", || {
        let d = scratch("bound");
        let mut db = store(&d);
        let any = |db: &Db| db.shared.cache_bound_any.load(AtomicOrdering::Acquire);
        db.r.bind_cache();
        assert!(any(&db), "the premise");
        pass_panics(&mut db);
        let r = catch_unwind(AssertUnwindSafe(|| {
            db.put(&key(0), b"beside");
            db.commit().unwrap();
        }));
        assert!(said(r).contains("a test's panic"));
        db.put(&key(0), b"after");
        db.commit().unwrap();
        assert_eq!((db.r.fs().cache_bound.get(), any(&db)), (false, false));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    })
}

/// What a pass left half done is read by nobody: the writes it had taken
/// off the log and filed into no form are in every scan made after its
/// panic was caught, the writer's and a handle's, whose forms are the
/// ones the pass published.
#[test]
fn a_scan_past_a_caught_panic_reads_the_writes_its_pass_had_taken() {
    ends("the scans", || {
        let d = scratch("half");
        let mut db = store(&d);
        let h = db.reader().unwrap();
        let mut model: Vec<Vec<u8>> = (0..KEYS)
            .map(|i| format!("first-{i}").into_bytes())
            .collect();
        let scan = |r: &Reader| {
            let mut got = vec![Vec::new(); KEYS as usize];
            let mut n = 0;
            r.scan(b"", usize::MAX, |_, v| {
                got[n] = v.to_vec();
                n += 1;
            })
            .unwrap();
            got
        };
        // The blocks the state publishes a form of, for a handle to read.
        let published = |db: &Db| {
            let _op = db.op();
            let st = db.state();
            st.forms
                .iter()
                .flat_map(|f| f.iter())
                .map(|s| s.load(AtomicOrdering::Acquire))
                // SAFETY: pinned by the operation.
                .filter(|p| !p.is_null() && !matches!(*unsafe { &**p }.form, Cached::Wide(_)))
                .count()
        };
        let sh = db.shared.clone();
        let mut round = 0u32;
        let raised = loop {
            assert!(round < 2000, "premise: a pass settles");
            // Scans keep the forms worth filing into, and each round's keys
            // lie in blocks the one before wrote nothing of: a form over a
            // block with writes reads them from the table itself, and one
            // over a clean block says there are none.
            let r = catch_unwind(AssertUnwindSafe(|| {
                for i in (round * 53 % 97..KEYS).step_by(97) {
                    let v = format!("round-{round}-{i}").into_bytes();
                    db.put(&key(i), &v);
                    model[i as usize] = v;
                }
                db.commit().unwrap();
                assert!(scan(&h) == model, "premise: a handle's scan");
                assert!(scan(&db) == model, "premise: the writer's scan");
            }));
            if r.is_err() {
                break r;
            }
            if published(&db) > 0 {
                panics(&db, PANIC_SETTLE);
            }
            round += 1;
        };
        assert!(said(raised).contains("a test's panic"));
        assert_eq!(sh.panics.load(AtomicOrdering::Acquire), 0);
        assert_eq!(published(&db), 0, "forms of an upkeep given up");
        for after in 0..8 {
            assert!(scan(&db) == model, "the writer's scan, {after}");
            assert!(scan(&h) == model, "a handle's scan, {after}");
            let i = 5 + after;
            db.put(&key(i), b"after");
            model[i as usize] = b"after".to_vec();
            db.commit().unwrap();
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    })
}

/// An ask that waits behind the segment work's panic is answered.
#[test]
fn an_ask_behind_the_segment_works_panic_is_refused() {
    ends("the ask", || {
        let d = scratch("ask");
        let mut db = store(&d);
        let paused = db.pause_segment_work().expect("the segment work paused");
        assert!(db.panic_segment_work());
        // Sent before the panic or after it, the ask is refused.
        drop(paused);
        let e = db.settle().expect_err("the work has stopped");
        assert!(e.to_string().contains("segment work"), "{e}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    })
}

/// The segment work's own panic leaves its seal, and one handed after it,
/// joined by the drop: the work was dropped by the unwind, and each ran on
/// past the store's lock.
#[test]
fn a_drop_past_the_segment_works_panic_joins_its_seals() {
    let d = scratch("work");
    let mut db = store(&d);
    db.hold_seal_landing(true);
    db.put(&key(0), b"sealed");
    db.commit().unwrap();
    db.seal().unwrap();
    assert!(db.panic_segment_work());
    let sh = db.shared.clone();
    crate::bytes::wait_for("the seal queue stopped", || {
        sh.seal_wedged.load(AtomicOrdering::Acquire)
    });
    let e = db.flush().expect_err("the work's failure is kept");
    assert!(e.to_string().contains("panicked"), "{e}");
    assert!(threads(&sh) > 1, "premise: a seal in flight");
    drop(db);
    assert_eq!(threads(&sh), 0, "threads past the drop");
    let db = Db::open(&d, Options::default()).unwrap();
    let mut got = Vec::new();
    db.read_all(&key(0), |v| got.push(v.to_vec())).unwrap();
    assert_eq!(got, [b"sealed".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// And so a seal handed after the panic, which waits in the channel, and a
/// merge that was in flight.
#[test]
fn a_drop_past_the_segment_works_panic_joins_a_merge_and_a_seal_in_the_channel() {
    for merge in [false, true] {
        let d = scratch(&format!("work-{merge}"));
        let mut db = store(&d);
        if merge {
            // Held before it reads anything, so that the drop, which lifts
            // the hold, has the whole of it to wait for.
            db.hold_merge_start(true);
            for round in 0..16u32 {
                for i in 0..KEYS {
                    let mut v = format!("round-{round}-{i}").into_bytes();
                    v.resize(2048, b'.');
                    db.put(&key(i), &v);
                }
                db.commit().unwrap();
                db.seal().unwrap();
                if db.in_flight().1 {
                    break;
                }
            }
            crate::bytes::wait_for("a merge in flight", || {
                db.commit().unwrap();
                db.in_flight().1
            });
            assert!(db.panic_segment_work());
        } else {
            let paused = db.pause_segment_work().expect("the segment work paused");
            assert!(db.panic_segment_work());
            db.hold_seal_landing(true);
            db.put(&key(0), b"sealed");
            db.commit().unwrap();
            db.seal().unwrap();
            drop(paused);
        }
        let sh = db.shared.clone();
        crate::bytes::wait_for("the seal queue stopped", || {
            sh.seal_wedged.load(AtomicOrdering::Acquire)
        });
        assert!(threads(&sh) > 1, "premise: a thread in flight");
        drop(db);
        assert_eq!(threads(&sh), 0, "threads past the drop, merge {merge}");
        let db = Db::open(&d, Options::default()).unwrap();
        let mut n = 0;
        db.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
        assert_eq!(n, KEYS, "merge {merge}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// And the builds of form files: one of the segment work's own, held, and
/// one at a merge's finish, which lingers past its count.
#[test]
fn a_drop_past_the_segment_works_panic_joins_its_form_builds() {
    let stopped = |sh: &Shared| {
        crate::bytes::wait_for("the seal queue stopped", || {
            sh.seal_wedged.load(AtomicOrdering::Acquire)
        })
    };
    let d = scratch("form-build");
    let mut db = Db::create(
        &d,
        Options {
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            zpages_eager: true,
            zpages_hold_build: true,
            publish_in_background: true,
            ..Options::default()
        },
    )
    .unwrap();
    for i in 0..KEYS {
        db.put(&key(i), &[b'v'; 512]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    crate::bytes::wait_for("the build at its hold", || db.zpage_build_waiting());
    assert!(db.panic_segment_work());
    let sh = db.shared.clone();
    stopped(&sh);
    assert!(threads(&sh) > 1, "premise: a build in flight");
    drop(db);
    assert_eq!(threads(&sh), 0, "threads past the drop");
    assert!(
        sh.form_joining.load(AtomicOrdering::Acquire),
        "the build was not joined"
    );
    let _ = std::fs::remove_dir_all(&d);

    let (d, out) = (scratch("finish-build"), scratch("finish-build-out"));
    std::fs::create_dir_all(&out).unwrap();
    let db = store(&d);
    let sh = db.shared.clone();
    sh.finish_end_pause.store(true, AtomicOrdering::Release);
    ZFinish {
        dir: out.clone(),
        plan: zfile::BuildPlan::new(0, false),
        shared: sh.clone(),
        slots: 1,
        trace: false,
        epoch: std::time::Instant::now(),
    }
    .build(&Db::seg_name(7, 7));
    crate::bytes::wait_for("the build's end", || {
        sh.z_finish_live.load(AtomicOrdering::Acquire) == 0
    });
    assert!(db.panic_segment_work());
    stopped(&sh);
    let closing = std::thread::spawn(move || drop(db));
    // The drop at its join of the build's thread, or over without it.
    crate::bytes::wait_for("the drop's join of the build, or its end", || {
        sh.finish_joining.load(AtomicOrdering::Acquire) || closing.is_finished()
    });
    let joined = sh.finish_joining.load(AtomicOrdering::Acquire);
    sh.finish_end_pause.store(false, AtomicOrdering::Release);
    closing.join().unwrap();
    assert!(joined, "the drop returned beside a build's thread");
    for d in [d, out] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A crash ends the segment work past its panic as it ends it before one.
#[test]
fn a_crash_past_the_segment_works_panic_returns() {
    ends("the crash", || {
        let d = scratch("crash");
        let mut db = store(&d);
        db.put(&key(0), b"kept");
        db.commit().unwrap();
        assert!(db.panic_segment_work());
        let sh = db.shared.clone();
        crate::bytes::wait_for("the seal queue stopped", || {
            sh.seal_wedged.load(AtomicOrdering::Acquire)
        });
        db.crash();
        assert_eq!(threads(&sh), 0);
        let db = Db::open(&d, Options::default()).unwrap();
        let mut got = Vec::new();
        db.read_all(&key(0), |v| got.push(v.to_vec())).unwrap();
        assert_eq!(got, [b"kept".to_vec()]);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    })
}
