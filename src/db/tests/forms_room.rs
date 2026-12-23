//! What a store holds of the time it kept forms is let go where they are
//! given up: read against a store without them, each would be wrong.

use super::*;

fn store(name: &str) -> (PathBuf, Db) {
    let d = std::env::temp_dir().join(format!(
        "supdb-next-forms-room-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(
        &d,
        Options {
            publish_in_background: false,
            forms_trim_bytes: 0,
            ..Options::default()
        },
    )
    .unwrap();
    for i in 0..5_000u32 {
        db.put(&i.to_be_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    (d, db)
}

/// The cache's bytes go to none with the forms: with the size it had, a
/// misfit read after is called the cache's own
/// (`Maint::z_misfit_is_the_caches`).
#[test]
fn forms_given_up_leave_no_cache_to_blame() {
    let (d, db) = store("seen");
    let seen = &db.shared.cache_seen;
    seen.store(1 << 20, AtomicOrdering::Relaxed);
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
        m.z_rewarm_join();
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

/// What was waited on faults is the point reads' to charge the cache with
/// only where point reads faulted: a scan's own is its own.
#[test]
fn faults_of_scans_alone_are_not_charged_to_the_cache() {
    let (d, mut db) = store("scans-fault");
    db.with_maint(|m| {
        let now = std::time::Duration::from_secs(100);
        let owed = |m: &Maint| m.shared.fault_ns.load(AtomicOrdering::Relaxed);
        m.z_misfit_caches = true;
        m.z_kept = (u64::MAX, now);
        let mut census = zselect::Census::default();
        census.scans.faults = 9;
        m.z_census_last.cwait += 500;
        assert!(!m.z_faults_are_the_caches(&census, now));
        assert_eq!(owed(m), 0);
        census.reads.faults = 1;
        m.z_census_last.cwait += 700;
        assert!(m.z_faults_are_the_caches(&census, now));
        assert_eq!(owed(m), 700);
        Ok(())
    })
    .unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
