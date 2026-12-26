use super::*;

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:07}").into_bytes()
}

/// The writer's calls that drop every form its upkeep holds, made while
/// the upkeep thread's pass is between two of the keys whose blocks it
/// finds: the pass gives its forms up there, and files none of the rest.
fn dropped_mid_settle(name: &str, call: impl FnOnce(Db) -> Option<Db>) {
    let d = std::env::temp_dir().join(format!("supdb-next-drop-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Background(1),
        partition_bytes: Some(256 << 10),
        seal_bytes: 16 << 20,
        seal_max_pct: 0,
        forms_settle_every: false,
        forms_settle_builds: false,
        // The held log, whose bursts are lent and never waited for
        // (`Options::held_bursts_lend`).
        sync: SyncPolicy::Explicit,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 20_000u32;
    for k in 0..keys {
        db.put(&key(k), b"loaded");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let read = |r: &Reader, want: u32| {
        let (mut n, mut written) = (0, 0);
        r.scan(&key(0), keys as usize, |_, v| {
            n += 1;
            written += u32::from(v == b"written");
        })
        .unwrap();
        assert_eq!((n, written), (keys, want));
    };
    read(&db, 0);
    // The first commit after a scan files its batch at the commit.
    db.put(&key(0), b"written");
    db.commit().unwrap();
    db.settle().unwrap();
    let shared = db.shared.clone();
    let count = |a: &AtomicU64| a.load(AtomicOrdering::Relaxed);
    let filed = |db: &Db| db.settle_density()[1];
    let before = (filed(&db), count(&shared.abandons));
    let applied = count(&shared.apply_abandons);
    shared.upkeep_hold_at.store(16, AtomicOrdering::Release);
    let burst = 1000;
    for k in 1..burst {
        db.put(&key(k * 7), b"written");
    }
    db.commit().unwrap();
    crate::bytes::wait_for("a pass held inside its settle", || {
        shared.upkeep_holding.load(AtomicOrdering::Acquire)
    });
    let after = call(db);
    assert_eq!(count(&shared.abandons), before.1 + 1, "given up once");
    assert_eq!(
        count(&shared.apply_abandons),
        applied,
        "heard among the keys, not once all their blocks were found"
    );
    if let Some(mut db) = after {
        shared.upkeep_hold_at.store(0, AtomicOrdering::Release);
        assert_eq!(filed(&db), before.0, "keys filed past the ask");
        assert_eq!(
            shared.abandon_at.load(AtomicOrdering::Relaxed),
            u64::MAX,
            "the ask withdrawn"
        );
        assert!(!shared.outran(), "the writes did not outrun the upkeep");
        read(&db, burst);
        // And the upkeep goes on: a burst after the scan is filed.
        db.put(&key(0), b"written");
        db.commit().unwrap();
        db.settle().unwrap();
        let filed0 = filed(&db);
        for k in 1..burst {
            db.put(&key(k * 7), b"written");
        }
        db.commit().unwrap();
        db.settle().unwrap();
        assert!(filed(&db) > filed0, "a burst after is filed");
        read(&db, burst);
        drop(db);
    }
    drop(shared);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_rollback_does_not_wait_out_a_settle() {
    dropped_mid_settle("rollback", |mut db| {
        // More than the live table holds, and than may stand in it as a
        // hole: the table is made again, and the forms go with it.
        for k in 10_000..13_000 {
            db.put(&key(k), b"staged");
        }
        let sh = db.shared.clone();
        let made = || sh.seal_counts.tables_remade.load(AtomicOrdering::Relaxed);
        let before = made();
        db.rollback().unwrap();
        assert_eq!(made(), before + 1, "premise");
        Some(db)
    });
}

#[test]
fn a_close_does_not_wait_out_a_settle() {
    dropped_mid_settle("close", |db| {
        drop(db);
        None
    });
}

/// An ask that stands when the writer drops the forms stands after it: a
/// writer that found no scan worth its forms made it once, and no pass has
/// marked the store given up until a scan (`Db::unscanned_look`).
#[test]
fn a_drop_puts_back_the_ask_it_stood_over() {
    let d = std::env::temp_dir().join(format!("supdb-next-drop-over-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Background(1),
        sync: SyncPolicy::Explicit,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..20_000 {
        db.put(&key(k), b"loaded");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.scan(&key(0), 10, |_, _| ()).unwrap();
    // Held inside its pass until the writer asks for the upkeep: the ask is
    // made past the pass's own looks, and the drop's is the one it finds.
    // Held before its pass, a thread that had the upkeep out gave it back
    // to no one.
    db.hold_upkeep_unwanted(true);
    for k in 0..1000 {
        db.put(&key(k), b"written");
    }
    db.commit().unwrap();
    assert!(!db.fs_home(), "premise: the upkeep is lent");
    crate::bytes::wait_for("the pass held", || {
        db.shared.upkeep_holding.load(AtomicOrdering::Acquire)
    });
    let op = db.op();
    let scans = db.shared.scans_all();
    db.shared.abandon_at.store(scans, AtomicOrdering::Release);
    assert!(db.bring_fs_home_to_drop().is_none());
    assert_eq!(db.shared.abandon_at.load(AtomicOrdering::Relaxed), scans);
    drop(op);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A publish that asks for the forms leaves the ask of a writer waiting to
/// drop them all: its own goes stale at the next scan, and that one's not.
#[test]
fn a_publish_leaves_the_ask_to_drop_standing() {
    let d = std::env::temp_dir().join(format!("supdb-next-drop-ask-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(&d, Options::default()).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let ask = &db.shared.abandon_at;
    let publish = || {
        let op = db.op();
        let keep = Some(Keep { from: 0, bytes: 0 });
        db.shared.upkeep_lives.store(0, AtomicOrdering::SeqCst);
        Db::ask_abandon(&db.opts, &db.shared, db.r.state(), keep);
        drop(op);
        ask.swap(u64::MAX, AtomicOrdering::AcqRel)
    };
    assert_eq!(
        publish(),
        db.shared.scans_all(),
        "premise: the publish asks"
    );
    ask.store(DROP_ASKED, AtomicOrdering::Release);
    assert_eq!(publish(), DROP_ASKED);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
