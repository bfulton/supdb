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
