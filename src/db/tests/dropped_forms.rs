use super::*;

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:07}").into_bytes()
}

/// The writer's calls that drop every form its upkeep holds, made while
/// the upkeep thread's pass is between two of the keys whose blocks it
/// finds: the pass gives its forms up there, and files none of the rest.
fn dropped_mid_settle(name: &str, call: impl FnOnce(Db) -> Option<Db>) {
    let d = crate::scratch::path(&format!("drop-{name}"));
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
    let d = crate::scratch::path("drop-over");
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
    let d = crate::scratch::path("drop-ask");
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

/// An upkeep pass asked to give its forms up inside a walk of a partition's
/// bounds, a piece's or the snapshot's, leaves the walk within `BOUNDS_LOOK`
/// boundaries, keeps no bounds and counts no form as not made. Not asked, it
/// walks to the bounds a seek of every block's first key finds; and a walk of
/// another handle's is walked whole beside the ask.
fn a_pass_asked_leaves_its_walks(name: &str, opts: Options) {
    let d = crate::scratch::path(&format!("left-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        l0_trigger: 100,
        // Told little memory, the store asks the pass to give up for the
        // tables that have landed.
        memory_budget: Some(table_ends::ROOM),
        ..opts
    };
    // Past what a head holds, so that every boundary placed is counted.
    let key = |k: u32| format!("key-{k:07}-and-its-end").into_bytes();
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 60_000u32;
    let write = |db: &mut Db, from: u32, step: usize| {
        for k in (from..2 * keys).step_by(step) {
            db.put(&key(k), b"value");
        }
        db.commit().unwrap();
    };
    write(&mut db, 0, 2);
    db.flush().unwrap();
    db.settle().unwrap();
    write(&mut db, 1, 8);
    db.seal().unwrap();
    db.settle().unwrap();
    write(&mut db, 3, 8);
    db.scan(&key(0), 1, |_, _| {}).unwrap();

    let pass = db.r.understudy();
    // SAFETY: the handle is this test's, and nothing borrows its forms.
    unsafe { *pass.fs.0.get() = Some(FormsState::new()) };
    pass.fs().abandoned.set(pass.not_asked());
    let (op, within) = (db.op(), pass.entered());
    let segs = db.r.segs();
    let levels: Vec<bool> = segs.iter().map(|s| s.level > 0).collect();
    assert_eq!(levels, [true, false], "premise: a piece over one partition");
    let (seg, piece) = (&segs[0], &segs[1]);
    let look = build::BOUNDS_LOOK as usize;
    assert!(seg.blocks() > 3 * look, "premise: a walk of several looks");
    let held = db.r.fs().scan_keys.borrow();
    let unsealed = &held.as_ref().expect("the scan's snapshot").1;
    let against = seg.blob.id();

    let asks = &db.shared.asks;
    let n = |c: &AtomicU64| c.load(AtomicOrdering::Relaxed);
    let placed = || (n(&asks.bounds_records) + n(&asks.bounds_by_head)) as usize;
    let of_piece = |r: &Reader| {
        piece.bounds.forget();
        let (at, _) = r.build_ctx().table_bounds(seg, &segs[1..], [0])?;
        Ok::<_, std::io::Error>(at[0].1.to_vec())
    };
    let of_snap = |r: &Reader| {
        unsealed.bounds.forget();
        BuildCtx::snap_bounds(r, seg, seg.blocks(), unsealed).map(|b| b.at.clone())
    };
    let read_key = |s: &Seg, r: usize| {
        let mut k = Vec::new();
        assert!(db.r.cache_key_at(s, r, &mut k));
        k
    };
    let sought = |seek: &dyn Fn(&[u8]) -> usize, len: usize| {
        let inner = (1..seg.blocks()).map(|b| seek(&read_key(seg, b * CACHE_BLOCK)) as u32);
        std::iter::once(0)
            .chain(inner)
            .chain(std::iter::once(len as u32))
            .collect::<Vec<_>>()
    };
    let in_piece: Vec<Vec<u8>> = (0..piece.blob.keys()).map(|r| read_key(piece, r)).collect();
    type BoundsWalk<'a> = &'a dyn Fn(&Reader) -> Result<Vec<u32>>;
    let walks: [(&str, BoundsWalk, Vec<u32>); 2] = [
        (
            "piece",
            &of_piece,
            sought(
                &|k| in_piece.partition_point(|p| p.as_slice() < k),
                in_piece.len(),
            ),
        ),
        (
            "snapshot",
            &of_snap,
            sought(&|k| unsealed.seek(k), unsealed.len()),
        ),
    ];
    for (what, walk, want) in &walks {
        let before = placed();
        assert_eq!(&walk(&pass).unwrap(), want, "{what}: a pass not asked");
        let whole = placed() - before;
        assert!(whole > 3 * look, "premise: {what}: {whole} counted");
        // The writer's ask, as `Reader::abandon_by_writer` reads it.
        let now = db.shared.scans_all();
        db.shared.abandon_at.store(now, AtomicOrdering::Release);
        // The writer's own, whose fill was given up: it walks on to its end.
        db.r.fs().abandoned.set(now);
        let read = walk(&db.r);
        db.r.fs().abandoned.set(db.r.not_asked());
        assert_eq!(&read.unwrap(), want, "{what}: another handle's");
        let (before, not_made) = (placed(), n(&db.shared.forms_not_made));
        let e = walk(&pass).map(|_| what).expect_err("a pass asked");
        let read = placed() - before;
        assert!(read <= look + 1, "{what}: {read} boundaries past the ask");
        assert!(pass.abandon_pending(), "{what}: the ask is noted");
        let kept = match *what {
            "piece" => piece.bounds.get(against).is_some(),
            _ => unsealed.bounds.get(against).is_some(),
        };
        assert!(!kept, "{what}: the bounds of a walk given up are kept");
        assert!(!pass.form_not_made(&e), "{what}: no damage");
        assert_eq!(n(&db.shared.forms_not_made), not_made, "{what}: no failure");
        db.shared
            .abandon_at
            .store(u64::MAX, AtomicOrdering::Release);
        pass.fs().abandoned.set(pass.not_asked());
    }
    drop(held);
    drop(within);
    drop(op);
    drop(pass);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_pass_asked_to_give_up_leaves_its_bounds_walk() {
    a_pass_asked_leaves_its_walks("clear", Options::default());
}

/// An upkeep pass asked to give its forms up while it files the keys created
/// since the snapshot into the table it makes, by the writer or by the tables
/// that have landed behind its pin, is done within sixty-four of them: it
/// makes no table and counts no form as not made. Not asked, it files every
/// key, as the writer's own does beside the ask.
#[test]
fn a_pass_asked_to_give_up_makes_no_table() {
    use reader_forms::KEY_TABLED;
    // What asks a pass of this store to give up.
    type Ask = &'static dyn Fn(&Shared);
    let d = crate::scratch::path("untabled");
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        // Told little memory, the store asks the pass to give up for the
        // tables that have landed.
        memory_budget: Some(table_ends::ROOM),
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..4000 {
        db.put(&key(2 * k), b"value");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.scan(&key(0), 1, |_, _| {}).unwrap();
    let created = 5000u32;
    for k in 0..created {
        db.put(&key(2 * k + 1), b"since");
    }
    db.commit().unwrap();

    let pass = db.r.understudy();
    // SAFETY: the handle is this test's, and nothing borrows its forms.
    unsafe { *pass.fs.0.get() = Some(FormsState::new()) };
    pass.fs().abandoned.set(pass.not_asked());
    let (op, within) = (db.op(), pass.entered());
    let segs = db.r.segs();
    assert_eq!(segs.len(), 1, "premise: one partition");
    let seg = &segs[0];
    assert!(
        seg.blocks() < build::BOUNDS_LOOK as usize,
        "premise: no look in the walks of its bounds"
    );
    assert_eq!(db.r.mem().len(), created as usize, "premise: keys created");
    let all: Vec<u32> = (0..created).collect();
    let (own, sh) = (db.r.fs(), &db.shared);
    *pass.fs().snap_added.borrow_mut() = all.clone();
    let held = own.scan_keys.borrow();
    let unsealed = &held.as_ref().expect("the scan's snapshot").1;

    let filed = std::rc::Rc::new(std::cell::Cell::new(0));
    let table = |r: &Reader| {
        filed.set(0);
        let made = r.make_table_kept_up(seg, &[], unsealed);
        KEY_TABLED.set(None);
        made.map(|t| (t.filed, filed.get()))
    };
    // `ask` made as the `at`th key is filed.
    let asks = |at: u32, ask: Ask| {
        let (n, sh) = (filed.clone(), db.shared.clone());
        KEY_TABLED.set(Some(Box::new(move || {
            n.set(n.get() + 1);
            if n.get() == at {
                ask(&sh);
            }
        })));
    };
    let whole = (created as usize, created);
    asks(0, &|_| ());
    assert_eq!(table(&pass).unwrap(), whole, "a pass not asked");
    let keep = sh.keep_bytes.load(AtomicOrdering::Relaxed);
    let by: [(&str, Ask); 2] = [
        ("the writer", &|sh| {
            sh.abandon_at.store(sh.scans_all(), AtomicOrdering::Release);
        }),
        ("its pin", &|sh| {
            sh.keep_bytes.store(1, AtomicOrdering::Relaxed);
            sh.tables_landed.fetch_add(1, AtomicOrdering::Release);
        }),
    ];
    for (who, ask) in by {
        for at in [1, 64, 1000, created - 64] {
            let what = format!("asked by {who} at key {at}");
            pass.fs()
                .pass_landed
                .set(sh.tables_landed.load(AtomicOrdering::Acquire));
            pass.fs().abandon_pinned.set(false);
            let not_made = sh.forms_not_made.load(AtomicOrdering::Relaxed);
            asks(at, ask);
            let e = table(&pass).expect_err(&what);
            assert!(
                (at..at + 64).contains(&filed.get()),
                "{what}: {} keys filed",
                filed.get()
            );
            assert!(pass.abandon_pending(), "{what}: the ask is noted");
            assert_eq!(pass.fs().abandon_pinned.get(), who == "its pin", "{what}");
            assert!(!pass.form_not_made(&e), "{what}: no damage");
            assert_eq!(
                sh.forms_not_made.load(AtomicOrdering::Relaxed),
                not_made,
                "{what}: no failure"
            );
            // The writer's own, whose commit waits for it, beside the ask.
            let was = own.snap_added.replace(all.clone());
            asks(0, &|_| ());
            assert_eq!(table(&db.r).unwrap(), whole, "{what}: the writer's");
            *own.snap_added.borrow_mut() = was;
            sh.abandon_at.store(u64::MAX, AtomicOrdering::Release);
            sh.keep_bytes.store(keep, AtomicOrdering::Relaxed);
            pass.fs().abandoned.set(pass.not_asked());
        }
    }
    drop(held);
    drop(within);
    drop(op);
    drop(pass);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_pass_asked_to_give_up_leaves_its_bounds_walk_under_a_cipher() {
    let encryption = Encryption::Cipher(vault::tests::cipher(7));
    let opts = Options {
        encryption,
        ..Options::default()
    };
    a_pass_asked_leaves_its_walks("cipher", opts);
}
