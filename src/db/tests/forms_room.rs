//! What a store holds of the time it kept forms is let go where they are
//! given up: read against a store without them, each would be wrong.

use super::*;

/// `opts` with the machine's refaults stated, and none: room to build the
/// forms a commit files into (`Reader::settle_room`), for a test that says
/// what a commit files, builds or publishes. Read from a machine short of
/// page cache, a neighbour's refaults take the room and a commit files
/// nothing. A seam a test gives is its own, with the rate it states.
pub(super) fn room_to_build(mut opts: Options) -> Options {
    let inject = opts.zpages_inject.get_or_insert_with(Default::default);
    if inject.refault_rate().is_none() {
        inject.set_refault_rate(0.0);
    }
    opts
}

fn store(name: &str) -> (PathBuf, Db) {
    let d = crate::scratch::path(&format!("forms-room-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(
        &d,
        room_to_build(Options {
            publish_in_background: false,
            forms_trim_bytes: 0,
            ..Options::default()
        }),
    )
    .unwrap();
    for i in 0..5_000u32 {
        db.put(&i.to_be_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.shared.await_owed_landing();
    (d, db)
}

/// The cache's bytes go to none with the forms: with the size it had, a
/// misfit read after is called the cache's own
/// (`Maint::z_misfit_is_the_caches`).
#[test]
fn forms_given_up_leave_no_cache_to_blame() {
    let (d, db) = store("seen");
    let seen = &db.shared.own().writers;
    db.r.set_cache_bytes(1 << 20);
    assert_eq!(seen.load(AtomicOrdering::Relaxed), 1 << 20, "premise");
    let op = db.op();
    db.give_up_blocks(8);
    drop(op);
    assert_eq!(seen.load(AtomicOrdering::Relaxed), 0);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The most the process was read holding is forgotten at the look for the
/// raw files: a build after it is planned against what is held without the
/// forms.
#[test]
fn the_look_for_the_raw_files_forgets_what_the_forms_held() {
    let (d, mut db) = store("peak");
    db.with_maint(|m| {
        assert_eq!(m.z_anon_note(1 << 40), 1 << 40);
        assert_eq!(m.z_anon_note(1), 1 << 40, "premise: the window keeps it");
        m.z_refill_look();
        assert_eq!(m.z_anon_note(1), 1 << 40, "no look was due");
        m.shared.refill_due.store(true, AtomicOrdering::Release);
        m.z_refill_look();
        assert_eq!(m.z_anon_note(1), 1);
        m.join_z_finishes();
        Ok(())
    })
    .unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A refill begins with the group's refaults as they stand, where the
/// census was not reading them: counted from its last reading, what came
/// back since would be taken for the refill's and end it as it began.
#[test]
fn a_refill_counts_the_refaults_from_where_it_begins() {
    let (d, mut db) = store("refaults");
    db.with_maint(|m| {
        m.z_census_on = false;
        // The last reading long past: none of the group's yet.
        m.z_census_refaults = Some(0);
        m.shared
            .room_given
            .store(1000 * zselect::PAGE, AtomicOrdering::Relaxed);
        let now = std::time::Duration::from_secs(100);
        assert!(m.z_refilling(&zselect::Census::default(), now));
        assert_eq!(m.z_refill, 1000, "nothing came back yet");
        Ok(())
    })
    .unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The forms are published for a handle once it has scanned, and while it
/// is held: a handle that only gets leaves them the writer's own, which a
/// write patches without a copy.
#[test]
fn forms_are_published_for_the_handles_that_scan() {
    let (d, mut db) = store("scanners");
    let key = |i: u32| i.to_be_bytes();
    let scanners = |db: &Db| db.shared.scan_handles.load(AtomicOrdering::Relaxed);
    let r = db.reader().unwrap();
    db.scan(b"", usize::MAX, |_, _| ()).unwrap();
    // Whether a commit's write into a block left it for a publish to come.
    let left = |db: &mut Db| {
        db.put(&key(7), b"w");
        db.commit().unwrap();
        db.settle().unwrap();
        db.fs().dirty_any.get()
    };
    r.read_all(&key(7), |_| ()).unwrap();
    assert!(left(&mut db), "a handle that gets");
    assert_eq!(scanners(&db), 0);
    let mut seen = 0;
    r.scan(&key(7), 2, |_, v| seen += usize::from(v == b"w"))
        .unwrap();
    assert_eq!(seen, 1, "the write, which nothing published");
    r.scan(&key(7), 2, |_, _| ()).unwrap();
    assert_eq!(scanners(&db), 1, "one handle, counted once");
    assert!(!left(&mut db), "a handle that scans");
    let _gets = db.reader().unwrap();
    drop(r);
    assert_eq!(scanners(&db), 0);
    assert!(left(&mut db), "and none once it is dropped");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// What the cache is charged with is what the point reads that faulted
/// waited since the last look, and only where the misfit is the cache's.
#[test]
fn the_cache_is_charged_with_what_faulting_reads_waited() {
    let (d, mut db) = store("reads-fault");
    db.with_maint(|m| {
        let now = std::time::Duration::from_secs(100);
        let owed = |m: &Maint| m.shared.fault_ns.load(AtomicOrdering::Relaxed);
        let wait = |m: &Maint, ns| zfile::ZEvents::add(&m.shared.z.read_waits, ns);
        m.z_kept = (u64::MAX, now);
        wait(m, 500);
        assert!(!m.z_faults_are_the_caches(now));
        assert_eq!(owed(m), 0);
        m.z_misfit_caches = true;
        wait(m, 700);
        assert!(m.z_faults_are_the_caches(now));
        assert_eq!(owed(m), 700);
        Ok(())
    })
    .unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The cache is charged up to a second past the last commit that filed into
/// its forms and no further: with no writer to give the forms up, the faults
/// are the compact form's to end. The next commit that files is charged for
/// what is waited after it.
#[test]
fn the_cache_is_charged_for_a_second_past_the_last_commit() {
    let (d, mut db) = store("reads-fault-rest");
    db.with_maint(|m| {
        let step = std::time::Duration::from_nanos(1);
        let kept = std::time::Duration::from_secs(100);
        let owed = |m: &Maint| m.shared.fault_ns.load(AtomicOrdering::Relaxed);
        let wait = |m: &Maint| zfile::ZEvents::add(&m.shared.z.read_waits, 500);
        m.z_misfit_caches = true;
        m.z_kept = (u64::MAX, std::time::Duration::ZERO);
        wait(m);
        assert!(m.z_faults_are_the_caches(kept), "premise: just filed");
        assert_eq!((owed(m), m.z_kept.1), (500, kept));
        wait(m);
        assert!(m.z_faults_are_the_caches(kept + zselect::S1_PERIOD));
        assert_eq!(owed(m), 1000, "the second is not over");
        let over = kept + zselect::S1_PERIOD + step;
        wait(m);
        assert!(!m.z_faults_are_the_caches(over));
        assert_eq!(owed(m), 1000, "a writer at rest");
        m.shared.upkeep.passes.fetch_add(1, AtomicOrdering::Relaxed);
        wait(m);
        assert!(m.z_faults_are_the_caches(over + step), "it filed again");
        assert_eq!(owed(m), 1500);
        Ok(())
    })
    .unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// What a landing waits for the device in the boundary records its walk of
/// the bounds reads is owed by the forms the bounds are for, and once it has
/// come to what building them all would take the next commit gives them up,
/// with no read made since they were scanned. A nanosecond short of it they
/// stand. A walk that took no fault owes nothing for its time, and one over
/// keys whose heads place every boundary reads no record and stamps nothing.
#[test]
fn a_landing_that_waits_for_the_records_of_its_bounds_gives_the_forms_up() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Case {
        Waits,
        Short,
        Resident,
        Heads,
    }
    // Of fewer boundaries than a stretch, which the walk's end tells.
    const KEYS: u32 = 4_000;
    for case in [Case::Waits, Case::Short, Case::Resident, Case::Heads] {
        let d = crate::scratch::path(&format!("forms-room-landing-{case:?}"));
        let _ = std::fs::remove_dir_all(&d);
        let inject = std::sync::Arc::new(ZInject::new());
        let mut db = Db::create(
            &d,
            room_to_build(Options {
                publish_in_background: false,
                // No census, whose stamped operations take the faults too.
                zpages: ZPages::Off,
                upkeep: Upkeep::Background(1),
                zpages_inject: Some(inject.clone()),
                ..Options::default()
            }),
        )
        .unwrap();
        // The writer's own waits, which the machine's load sets, are not
        // counted.
        db.add_upkeep_wait(0);
        let key = |i: u32| match case {
            Case::Heads => i.to_be_bytes().to_vec(),
            _ => format!("{i:08}/longer than its head").into_bytes(),
        };
        let write = |db: &mut Db, v: &[u8]| {
            for i in 0..KEYS {
                db.put(&key(i), v);
            }
            db.commit().unwrap();
        };
        write(&mut db, b"v");
        db.flush().unwrap();
        db.settle().unwrap();
        db.scan(b"", usize::MAX, |_, _| ()).unwrap();
        // The first look at the forms, past which what is waited is owed.
        write(&mut db, b"w");
        db.settle().unwrap();

        let asks = &db.shared.asks;
        let count = |c: &AtomicU64| c.load(AtomicOrdering::Relaxed);
        let (walks, records) = (count(&asks.land_bounds), count(&asks.bounds_records));
        let blocks = u64::from(KEYS).div_ceil(CACHE_BLOCK as u64);
        assert!(blocks <= u64::from(RECORDS_TOLD), "premise: one stretch");
        let waited = blocks * FORM_BUILD_NS - u64::from(case == Case::Short);
        inject.op_cpu_ns.store(7, AtomicOrdering::Release);
        inject.op_wall_ns.store(7 + waited, AtomicOrdering::Release);
        if case != Case::Resident {
            inject.add_faults(1);
        }
        db.seal().unwrap();
        db.settle().unwrap();
        let asks = &db.shared.asks;
        assert_eq!(count(&asks.land_bounds), walks + 1, "premise: {case:?}");
        assert_eq!(
            count(&asks.bounds_records) - records,
            if case == Case::Heads { 0 } else { blocks - 1 },
            "premise, {case:?}: every boundary's own key is written again"
        );
        let owed = matches!(case, Case::Waits | Case::Short);
        assert_eq!(
            count(&db.shared.fault_ns),
            if owed { waited } else { 0 },
            "{case:?}"
        );
        assert!(!db.upkeep_outran(), "{case:?}: no commit since");
        db.put(&key(7), b"x");
        db.commit().unwrap();
        db.settle().unwrap();
        assert_eq!(db.upkeep_outran(), case == Case::Waits, "{case:?}");
        assert_eq!(
            db.stats().upkeep_abandons_unscanned,
            u64::from(case == Case::Waits),
            "{case:?}"
        );
        let mut seen = (0, 0);
        db.scan(b"", usize::MAX, |_, v| {
            seen.0 += 1;
            seen.1 += u32::from(v == b"w");
        })
        .unwrap();
        assert_eq!(seen, (KEYS, KEYS - 1), "{case:?}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What a landing waits for in the records its walk reads is told a stretch of
/// them at a time, beside what the scans pay back meanwhile, and each stretch's
/// once: nothing of one before its records are read, and the last with the walk.
#[test]
fn a_landings_waits_are_told_a_stretch_of_records_at_a_time() {
    const WAIT: u64 = 1_000;
    let d = crate::scratch::path("forms-room-stretches");
    let _ = std::fs::remove_dir_all(&d);
    let inject = std::sync::Arc::new(ZInject::new());
    let opts = Options {
        zpages: ZPages::Off,
        zpages_inject: Some(inject.clone()),
        ..Options::default()
    };
    let db = Db::create(&d, room_to_build(opts)).unwrap();
    inject.op_cpu_ns.store(7, AtomicOrdering::Release);
    inject.op_wall_ns.store(7 + WAIT, AtomicOrdering::Release);
    let told = || db.shared.fault_ns.load(AtomicOrdering::Relaxed) / WAIT;
    let waits = RecordWaits::new(&db.r);
    for stretch in 0..3 {
        // The fault of the stretch, which falls at its first record.
        inject.add_faults(1);
        for _ in 0..RECORDS_TOLD {
            waits.reading();
            assert_eq!(told(), stretch, "the stretches before it");
        }
    }
    for _ in 0..2 {
        waits.over();
        assert_eq!(told(), 3, "the last, and once");
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle whose scans all go by the merged path, no partition there to
/// hang blocks on or the forms off, is one the forms are published for:
/// its next scan may take the block path.
#[test]
fn a_handle_that_scans_by_the_merged_path_is_a_scanner() {
    for off in [false, true] {
        let (d, mut db) = store(if off { "off" } else { "merged" });
        let r = db.reader().unwrap();
        let scanners = |db: &Db| db.shared.scan_handles.load(AtomicOrdering::Relaxed);
        if off {
            let op = r.entered();
            r.signal_scan();
            drop(op);
        } else {
            let merged = db.shared.scans_merged.load(AtomicOrdering::Relaxed);
            let op = r.entered();
            r.note_merged_scan();
            r.note_merged_scan();
            drop(op);
            assert_eq!(
                db.shared.scans_merged.load(AtomicOrdering::Relaxed),
                merged + 1
            );
        }
        assert_eq!(scanners(&db), 1, "off {off}");
        db.scan(b"", usize::MAX, |_, _| ()).unwrap();
        db.put(&7u32.to_be_bytes(), b"w");
        db.commit().unwrap();
        db.settle().unwrap();
        assert!(!db.fs().dirty_any.get(), "off {off}: published for it");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The records' way back into the forms' room is owed work, whatever took
/// the trim thread's unpark.
#[test]
fn a_store_that_owes_a_refill_does_not_sleep() {
    let (d, mut db) = store("refill-owed");
    db.with_maint(|m| {
        // The flush's file is the next flush's to remove.
        let tmps = std::mem::take(&mut m.retiring_tmps);
        assert!(m.idle_now(), "premise: at rest");
        m.shared.refill_due.store(true, AtomicOrdering::Release);
        assert!(!m.idle_now());
        m.z_refill_look();
        m.join_z_finishes();
        assert!(m.idle_now(), "looked at");
        m.retiring_tmps = tmps;
        Ok(())
    })
    .unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// Forms given up owe a trim until one is asked with no copy of them
/// standing: a look made while the state that holds one is being replaced,
/// or while another's bytes come, takes nothing that it did not look at.
#[test]
fn a_trim_owed_is_asked_once_the_state_that_holds_a_copy_is_freed() {
    let (d, mut db) = store("trim-owed");
    db.scan(b"", usize::MAX, |_, _| ()).unwrap();
    let r = db.reader().unwrap();
    r.scan(b"", 1, |_, _| ()).unwrap();
    db.put(&7u32.to_be_bytes(), b"w");
    db.commit().unwrap();
    db.settle().unwrap();
    assert!(db.forms_in_states().0 > 0, "premise: published");
    r.snapshot();
    // The forms given up, a landing's copies in the state still.
    let scans = db.shared.scans_all();
    db.shared.outran_at.store(scans, AtomicOrdering::Release);
    let looks = std::rc::Rc::new(std::cell::Cell::new(0));
    AT_TRIM_OWED.set(Some(Box::new({
        let looks = looks.clone();
        move |sh: &Shared| {
            looks.set(looks.get() + 1);
            sh.trim_swept();
        }
    })));
    // The table of the write above frozen under a new state, with no commit
    // whose pass would find the forms given up.
    db.seal().unwrap();
    AT_TRIM_OWED.set(None);
    let asked = |db: &Db| db.shared.trim_wanted.load(AtomicOrdering::Acquire);
    assert!(looks.get() > 0, "premise: a state with copies replaced");
    assert!(db.forms_in_states().1, "premise: held by the snapshot");
    assert!(!asked(&db) && db.forms_waiting_trim() > 0);
    // The release that frees it asks.
    r.release();
    assert!(!db.forms_in_states().1, "premise: freed");
    assert!(asked(&db) && db.forms_waiting_trim() == 0);
    // Bytes that come between a look and its ask are the next look's.
    db.shared.owe_trim(3);
    AT_TRIM_LOOKED.set(Some(Box::new(|sh: &Shared| sh.owe_trim(3))));
    db.shared.trim_swept();
    AT_TRIM_LOOKED.set(None);
    assert_eq!(db.forms_waiting_trim(), 3);
    db.shared.trim_swept();
    assert_eq!(db.forms_waiting_trim(), 0);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The room of forms given up forgives the compact form's rent only where
/// the misfit was their bytes.
#[test]
fn only_the_caches_own_misfit_is_cured_by_its_room() {
    let (d, mut db) = store("cured");
    db.with_maint(|m| {
        let now = std::time::Duration::from_secs(100);
        for caches in [false, true] {
            m.z_misfit_caches = caches;
            let given = &m.shared.room_given;
            given.store(zselect::PAGE, AtomicOrdering::Relaxed);
            assert!(m.z_refilling(&zselect::Census::default(), now));
            assert_eq!(m.z_refill_cures, caches);
            // For as long as that room fills.
            m.z_misfit_caches = !caches;
            assert!(m.z_refilling(&zselect::Census::default(), now));
            assert_eq!(m.z_refill_cures, caches);
        }
        Ok(())
    })
    .unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
