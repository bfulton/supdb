//! Which operations the census counts and what of them it stamps: the
//! handle's outermost, and of a cursor the pages it walks.

use super::*;

/// Under a cipher too, where one is built.
const PAGED: &[bool] = if cfg!(all(target_os = "linux", feature = "cipher")) {
    &[false, true]
} else {
    &[false]
};

/// A store of 4,000 keys, `Auto`, its gate moved to the census's.
fn counted(name: &str, paged: bool) -> (PathBuf, Db) {
    let d = std::env::temp_dir().join(format!(
        "supdb-next-census-ops-{name}-{paged}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    let inject = std::sync::Arc::new(ZInject::new());
    let mut db = Db::create(
        &d,
        Options {
            encryption: match paged {
                #[cfg(all(target_os = "linux", feature = "cipher"))]
                true => Encryption::Cipher(vault::tests::cipher(12)),
                _ => Encryption::None,
            },
            zpages: ZPages::Auto,
            zpages_under_cipher: true,
            publish_in_background: false,
            // The faults a test's own, whatever the page cache does.
            zpages_inject: Some(inject),
            ..Options::default()
        },
    )
    .unwrap();
    for i in 0..4_000u32 {
        db.put(&key(i), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.shared.zgate.store(zselect::GATE_CENSUS);
    (d, db)
}

/// A handle the census counts, in a store whose controller does not run
/// beside the test.
fn reader(db: &Db) -> Reader {
    let h = db.reader().unwrap();
    h.attn.set(h.attn.get() | ATTN_CENSUS);
    h
}

fn key(i: u32) -> Vec<u8> {
    format!("k{i:08}").into_bytes()
}

/// Reads inside another operation are the outermost one's, though the
/// handle's depth carries a mark: a moved view's, in a scan's callback
/// that took a snapshot, or a rest's, beside a cursor of a store under a
/// cipher between two of its pages.
#[test]
fn a_read_inside_another_is_counted_by_no_window_whatever_marks_the_depth() {
    for &paged in PAGED {
        let (d, db) = counted("marks", paged);
        let h = reader(&db);
        let begun = |h: &Reader| {
            let w = h.zwin.get();
            (w.reads, w.scans)
        };
        let gets = || {
            for i in 0..20 {
                assert_eq!(h.read_all(&key(i), |_| ()).unwrap(), 1);
            }
        };
        gets();
        assert_eq!(begun(&h), (20, 0), "paged {paged}: the window counts");
        let mut inside = false;
        h.scan(b"", 1, |_, _| {
            h.snapshot();
            assert_ne!(h.depth.get(), h.depth_plain(), "premise: a mark");
            gets();
            inside = true;
        })
        .unwrap();
        assert!(inside);
        assert_eq!(begun(&h), (20, 1), "paged {paged}: in a callback");
        h.release();
        let mut c = h.cursor(b"", usize::MAX);
        c.next_value().unwrap();
        gets();
        // The mark is a read's that broke the cursor's rest, while it lasts.
        let marked = std::cell::Cell::new(false);
        h.read_all(&key(1), |_| marked.set(h.depth.get() != h.depth_plain()))
            .unwrap();
        assert_eq!(marked.get(), paged, "premise: a rest");
        assert_eq!(begun(&h), (20, 2), "paged {paged}: beside a cursor");
        drop(c);
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Whether the handle's census is in the middle of an operation's stamps.
fn counting(h: &Reader) -> bool {
    h.attn_open.get() & ATTN_COUNTING != 0
}

/// What a cursor's caller does between two of its values is in no stamp:
/// a page's stamps begin at the call that fills it, and the end's at the
/// call that ends it, whether the cursor is dropped part way or read to its
/// end. A page's own time is counted, and a cursor made inside another
/// operation leaves that one's stamps to it.
#[test]
fn a_cursors_stamps_are_its_pages_and_not_its_callers() {
    for whole in [false, true] {
        let (d, db) = counted(if whole { "whole" } else { "part" }, false);
        let h = reader(&db);
        let busy = |h: &Reader| h.zwin.get().busy[0];
        let mut c = h.cursor(b"", usize::MAX);
        assert!(!counting(&h), "made, it stands in its caller's hands");
        let made = busy(&h);
        assert!(made > 0, "its making is stamped");
        let (mut n, mut pages) = (0, 0);
        loop {
            let (was, called) = (busy(&h), std::time::Instant::now());
            let more = c.next_value().unwrap().is_some();
            assert!(!counting(&h), "between two values");
            if busy(&h) > was {
                pages += 1;
                assert!(h.zwin.get().t0 >= called, "from the call on");
            }
            if !more {
                break;
            }
            n += 1;
            if !whole {
                break;
            }
        }
        let called = std::time::Instant::now();
        let was = busy(&h);
        drop(c);
        assert!(busy(&h) == was || h.zwin.get().t0 >= called, "its drop");
        assert_eq!(n, if whole { 4_000 } else { 1 });
        assert!(pages >= if whole { 2 } else { 1 }, "its pages are counted");
        assert!(!counting(&h), "nothing is left begun");
        // Inside a scan, the scan's own stamps go on through it.
        let before = busy(&h);
        h.scan(b"", 1, |_, _| {
            let mut c = h.cursor(b"", 3);
            assert!(counting(&h), "a cursor in it leaves its stamps be");
            while c.next_value().unwrap().is_some() {}
            drop(c);
            assert!(counting(&h), "the scan is the operation");
        })
        .unwrap();
        assert!(busy(&h) > before && !counting(&h));
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A cursor's stamps end with its page wherever its read ends: under a
/// cursor made after it, and asked again once it has ended, when it reads
/// nothing.
#[test]
fn a_cursor_that_ended_leaves_no_stamp_begun() {
    for &paged in PAGED {
        let (d, db) = counted("ended", paged);
        let h = reader(&db);
        let mut first = h.cursor(b"", 3);
        let mut then = h.cursor(b"", 3);
        while first.next_value().unwrap().is_some() {}
        assert!(!counting(&h), "paged {paged}: ended under another");
        assert!(first.next_value().unwrap().is_none());
        assert!(!counting(&h), "paged {paged}: and asked again");
        while then.next_value().unwrap().is_some() {}
        assert!(!counting(&h));
        assert!(first.next_value().unwrap().is_none());
        assert!(!counting(&h), "paged {paged}: with nothing in progress");
        // Inside a scan, the scan's stamps stand.
        h.scan(b"", 1, |_, _| {
            let at = h.zwin.get().t0;
            assert!(first.next_value().unwrap().is_none());
            assert!(counting(&h) && h.zwin.get().t0 == at, "paged {paged}");
        })
        .unwrap();
        drop((first, then));
        assert_eq!(h.depth_plain(), 0);
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The group's refaults are an interval's from the first after the census
/// turns on: counted from the last reading of the time it was on before,
/// a stretch at rest was handed to one interval.
#[test]
fn the_census_begins_with_the_refaults_as_they_stand() {
    let (d, mut db) = counted("refaults", false);
    db.with_maint(|m| {
        let input = zselect::Input::default();
        let mut dec = m.zsel.step(&input);
        (dec.census, dec.gate) = (true, zselect::GATE_CENSUS);
        m.z_census_on = false;
        m.z_census_refaults = Some(7);
        m.z_apply(&dec, None, &input);
        assert!(m.z_census_on);
        assert_eq!(m.z_census_refaults, None, "turned on");
        m.z_census_refaults = Some(8);
        m.z_apply(&dec, None, &input);
        assert_eq!(m.z_census_refaults, Some(8), "on already");
        Ok(())
    })
    .unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What reads waited on faults is the wait of the point reads that
/// faulted, and of no other operation: not a read's that took no fault,
/// nor a scan's, whose wall is its callback's too, faulting or not.
#[test]
fn what_reads_waited_is_the_faulting_point_reads_own() {
    let (d, mut db) = counted("waits", false);
    let h = reader(&db);
    let inject = db.opts.zpages_inject.clone().unwrap();
    let slow = || std::thread::sleep(std::time::Duration::from_millis(1));
    let own = |h: &Reader| h.zwin.get().rwait[0];
    h.read_all(&key(1), |_| slow()).unwrap();
    h.scan(b"", 1, |_, _| {
        inject.add_faults_between(1);
        slow();
    })
    .unwrap();
    assert_eq!(h.zwin.get().opflt[0], [0, 1], "premise: the scan's fault");
    assert_eq!(own(&h), 0);
    h.read_all(&key(1), |_| {
        inject.add_faults_between(1);
        slow();
    })
    .unwrap();
    let waited = own(&h);
    assert!(waited > 0, "a read's that faulted");
    // Said as the window closes, a commit in it or none.
    let total = |db: &Db| db.shared.z.read_waits.load(AtomicOrdering::Relaxed);
    assert_eq!(total(&db), 0);
    for commit in [true, false] {
        let was = total(&db);
        if !commit {
            h.read_all(&key(1), |_| {
                inject.add_faults_between(1);
                slow();
            })
            .unwrap();
        }
        if commit {
            db.put(b"z", b"v");
            db.commit().unwrap();
        }
        let owed = own(&h);
        while h.zwin.get().rwait[0] != 0 {
            h.count(&key(2)).unwrap();
        }
        assert_eq!(total(&db) - was, owed, "commit {commit}");
    }
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// In a window past the length at which every read is stamped, the tail's
/// stamps stand for its reads: each waits a fault, and the sum is theirs.
#[test]
fn a_long_windows_waits_are_all_its_reads() {
    let (d, db) = counted("long", false);
    let h = reader(&db);
    let inject = db.opts.zpages_inject.clone().unwrap();
    inject.window_ops.store(4_096, AtomicOrdering::Release);
    inject.set_fault_cost(std::time::Duration::from_micros(1));
    let read = || {
        h.read_all(&key(1), |_| inject.add_faults_between(1))
            .unwrap()
    };
    while h.zwin.get().n != 4_096 {
        read();
    }
    let total = || db.shared.z.read_waits.load(AtomicOrdering::Relaxed);
    let was = total();
    let begun = h.zwin.get().reads;
    for _ in begun..4_097 {
        read();
    }
    assert!(h.zwin.get().reads < 4_096, "premise: the window closed");
    assert_eq!(total() - was, 4_096_000);
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The rests in SUSPECT double from the shortest to the longest, a read
/// that ended one begins them again, and so does another phase; the
/// group's refaults over a rest are no interval's.
#[test]
fn the_rests_in_suspect_double_until_a_read() {
    let (d, mut db) = counted("rests", false);
    db.with_maint(|m| {
        let sec = std::time::Duration::from_secs;
        // The controller's, which publishing inline leaves inert.
        m.z_auto = true;
        m.watch_rest = sec(4);
        let forever = m.fall_asleep().unwrap();
        assert_eq!(forever, IDLE_FOREVER, "in FITS");
        assert_eq!(m.watch_rest, sec(0));
        m.awake(true);
        for i in 0..100 {
            let input = zselect::Input {
                now: std::time::Duration::from_secs(i),
                model: Some(zselect::Model {
                    phi_raw: 0.0,
                    phi_z: None,
                    phi_z_scan: None,
                    refault_rate: 1000.0,
                    budget: 1 << 50,
                }),
                ..Default::default()
            };
            m.zsel.step(&input);
        }
        assert_eq!(m.zsel.phase(), zselect::Phase::Suspect, "premise");
        for want in [1, 2, 4, 8, 16, 32, 64, 64] {
            m.z_census_refaults = Some(7);
            assert_eq!(m.fall_asleep().unwrap(), sec(want));
            assert_eq!(m.z_census_refaults, None);
            m.awake(true);
        }
        m.fall_asleep().unwrap();
        // A read's part (`Reader::wake_idle_work`).
        m.shared.idle_asleep.0.store(false, AtomicOrdering::SeqCst);
        m.awake(true);
        assert_eq!(m.fall_asleep().unwrap(), sec(1), "after a read");
        m.awake(true);
        Ok(())
    })
    .unwrap();
    // Looks at the floor beside a read in flight, which holds what a flush
    // retires, are no rests.
    let h = db.reader().unwrap();
    h.read_all(&key(1), |_| {
        db.put(b"z", b"v");
        db.commit().unwrap();
        db.flush().unwrap();
        db.with_maint(|m| {
            for _ in 0..8 {
                assert_eq!(m.fall_asleep().unwrap(), MAINT_POLL, "premise");
                m.awake(true);
            }
            assert_eq!(m.watch_rest, std::time::Duration::from_secs(1));
            Ok(())
        })
        .unwrap();
    })
    .unwrap();
    drop(h);
    db.with_maint(|m| {
        let sec = std::time::Duration::from_secs;
        let read = |phi_raw| {
            Some(zselect::Model {
                phi_raw,
                phi_z: None,
                phi_z_scan: None,
                refault_rate: 0.0,
                budget: 1 << 50,
            })
        };
        // Its longest rest over, a reading that finds the store no longer
        // short is followed by the shortest, until the readings that say so
        // are enough.
        m.watch_rest = WATCH_REST_MAX;
        let mut at = sec(200);
        let mut rested = sec(0);
        while m.zsel.phase() == zselect::Phase::Suspect {
            m.zsel.step(&zselect::Input {
                now: at,
                model: read(0.0),
                ..Default::default()
            });
            let rest = m.fall_asleep().unwrap();
            m.awake(true);
            if m.zsel.phase() == zselect::Phase::Suspect {
                assert_eq!(rest, SHORT_LOOK_PERIOD, "a calm reading");
                at += rest;
                rested += rest;
            }
        }
        assert!(rested < WATCH_REST_MAX, "{rested:?}");
        Ok(())
    })
    .unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
