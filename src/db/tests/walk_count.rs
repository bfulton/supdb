use super::segment_open::KeysWithin;
use super::*;

/// A form build verifies through the segment's checks while pieces
/// are left to them, through checks the segment keeps for its builds
/// where nothing else checks it -- the same ones at every build -- and
/// not at all where the open verified it or the checks verified every
/// piece (`Seg::build_verify`).
#[test]
fn a_builds_verify_is_the_segments() {
    let dir = crate::scratch::path("build-verify");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for k in 0..3000u32 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("value-{k:05}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.close().unwrap();
    // The close promotes the piece: the store's one segment, whichever
    // level holds it.
    let piece = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| n.ends_with(".sup"))
        .expect("a segment");
    let store = std::sync::Arc::new(crate::flatindex::StoreChecks::default());
    let open =
        |k: KeyCheck| Seg::open(Home::at(&dir), &piece, false, false, true, k, &store).unwrap();

    let seg = open(KeyCheck::AtOpen);
    assert!(matches!(seg.build_verify(&store), zfile::KeyVerify::No));

    let seg = open(KeyCheck::AtFirstRead);
    let own = seg
        .lazy
        .as_ref()
        .and_then(|l| l.keys.clone())
        .expect("checks");
    assert!(!own.all(), "premise: pieces left to the reads");
    let zfile::KeyVerify::Through(c) = seg.build_verify(&store) else {
        panic!("pieces left: through the segment's checks");
    };
    assert!(std::sync::Arc::ptr_eq(&c, &own), "the segment's own checks");
    seg.blob.for_zfile().verify_through(&c).unwrap();
    assert!(own.all());
    assert!(matches!(seg.build_verify(&store), zfile::KeyVerify::No));

    let seg = open(KeyCheck::Never);
    let (zfile::KeyVerify::Through(a), zfile::KeyVerify::Through(b)) =
        (seg.build_verify(&store), seg.build_verify(&store))
    else {
        panic!("unchecked: through the segment's build checks");
    };
    assert!(
        std::sync::Arc::ptr_eq(&a, &b),
        "the same checks at every build"
    );
    let before = store.hashed();
    seg.blob.for_zfile().verify_through(&a).unwrap();
    assert!(store.hashed() > before, "kept for the store");
    drop(seg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The ordered index's builder takes what its segment's records can hold
/// and refuses a key past it, as damage, with none kept past it: a walk
/// that hands one long key over and over, as a section forged to point
/// every rank at one record would, holds no more than the records' bytes.
#[test]
fn an_index_is_not_composed_of_more_than_its_records() {
    let long = [b'k'; 60_000];
    let walked = |times: usize, records: usize| {
        Seg::keys_within(times, long.len(), records, |push| {
            (0..times).for_each(|_| push(&long));
            Ok(())
        })
    };
    assert_eq!(walked(3, 180_000).unwrap().len(), 3);
    let mut keys = KeysWithin::new(130_000);
    (0..9).for_each(|_| keys.push(&long));
    assert_eq!(keys.b.len(), 2, "a key past the room is kept");
    assert_eq!(KeysWithin::new(usize::MAX).room, u32::MAX as usize);
    for (times, records) in [(4, 180_000), (2, 119_999)] {
        let e = walked(times, records).err().expect("more than the records");
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
        assert!(e.to_string().contains("records that overlap"), "{e}");
    }
}

/// A walk is counted under random advice where its reader was advised
/// random last (`Walk::note`, `Blob::advised_random`), and not after
/// the reader was advised normal again: what `tests/walks.rs` holds at
/// none is a count that fires.
#[test]
fn a_walk_under_random_advice_is_counted() {
    let dir = crate::scratch::path("walk-count");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opts = Options::default();
    let tmp = dir.join("seal-00000003.tmp");
    let mut w = PieceWriter::create(&tmp, &Db::segment_opts(&opts), 0, opts.inline_bytes).unwrap();
    for i in 0..100u32 {
        w.begin(format!("key-{i:04}").as_bytes()).unwrap();
        w.value(b"v");
        w.end_with(false).unwrap();
    }
    drop(w.finish_unsynced().unwrap());
    let blob = Blob::open_with(vault::map(&tmp).unwrap(), Default::default()).unwrap();
    let random = |w: Walk| Db::in_order_walks()[w as usize][1];
    let before = random(Walk::Bare);
    Seg::for_each_key(&blob, Walk::Bare, |_| {}).unwrap();
    assert_eq!(random(Walk::Bare), before, "a walk unadvised");
    blob.advise_random();
    Seg::for_each_key(&blob, Walk::Bare, |_| {}).unwrap();
    assert_eq!(random(Walk::Bare), before + 1, "a walk advised random");
    blob.advise_normal();
    Seg::for_each_key(&blob, Walk::Bare, |_| {}).unwrap();
    assert_eq!(
        random(Walk::Bare),
        before + 1,
        "a walk advised normal again"
    );
    drop(blob);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scan that walks without the block cache learns whether a level-0 piece
/// stands from one segment, over a store of a few partitions as over one of
/// many, with a piece standing and with none, and from inside another scan's
/// callback; and it answers every key.
#[test]
fn a_scan_asks_one_segment_whether_a_piece_stands() {
    let mut parts = Vec::new();
    for n in [2_000u32, 40_000] {
        let dir = crate::scratch::path(&format!("pieces-{n}"));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            zpages: ZPages::Off,
            scan_block_cache: false,
            partition_bytes: Some(16 << 10),
            l0_trigger: 100,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let key = |i: u32| format!("key-{i:06}").into_bytes();
        for i in 0..n {
            db.append(&key(i), &[b'v'; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        parts.push(db.levels().0);
        for piece in [false, true] {
            if piece {
                db.append(&key(7), b"w");
                db.commit().unwrap();
                db.seal().unwrap();
                db.settle().unwrap();
            }
            assert_eq!(db.levels().1, usize::from(piece), "premise");
            let r = db.reader().unwrap();
            let asked = || segment_open::PIECES_ASKED.with(std::cell::Cell::get);
            let before = asked();
            let mut got = Vec::new();
            r.scan(&key(5), 10, |k, _| {
                if got.last().is_none_or(|l: &Vec<u8>| l != k) {
                    got.push(k.to_vec());
                }
            })
            .unwrap();
            assert_eq!(asked() - before, 1, "{n} keys, a piece {piece}");
            assert_eq!(got, (5..15).map(key).collect::<Vec<_>>());
            // From inside a scan's callback, a scan of its own.
            let (before, mut inner) = (asked(), 0);
            r.scan(&key(5), 1, |_, _| {
                inner += r.scan(&key(20), 10, |_, _| {}).unwrap();
            })
            .unwrap();
            assert_eq!(inner, 10);
            assert_eq!(asked() - before, 2, "{n} keys, a piece {piece}: inside");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(parts[1] >= 8 * parts[0].max(1), "premise: {parts:?}");
}

/// Options of a store whose segment work advises no segment of its own
/// accord, for the tests that do so by hand: over a platform that counts the
/// page cache against a limit it leaves segments the kernel's advice in a
/// stretch of commits (`Maint::quiet_look`), where a scan then lists none,
/// and under a memory stated it reads no such limit (`Maint::fill_look`).
fn advised_by_hand() -> Options {
    Options {
        memory_budget: Some(1 << 30),
        ..Options::default()
    }
}

/// A walk that asked the store's word in a phase of long scans, and found
/// the phase ended by the time it holds the list, advises nothing and lists
/// nothing: the look that puts back what is listed may have been and gone.
/// In a fill it lists what it walks and asks nothing of the kernel, which
/// the fill has.
#[test]
fn a_phase_ended_before_the_list_is_held_advises_nothing() {
    let dir = crate::scratch::path("phase-late");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, advised_by_hand()).unwrap();
    db.append(b"key", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    let np = r.state().parts;
    assert!(np >= 1, "premise: a partition");
    let left = || {
        r.scan_enters(0);
        let listed = r.shared.near().len();
        assert_eq!(
            r.segs()[0].near.load(AtomicOrdering::Relaxed),
            listed == 1,
            "listed is left"
        );
        listed
    };
    let word = &r.shared.advice;
    let asked = || r.shared.z.seg_advices.load(AtomicOrdering::Relaxed);
    let before = asked();
    for ended in [ADVICE_FAR, ADVICE_FAR | ADVICE_FILL] {
        word.store(ended, AtomicOrdering::Relaxed);
        assert_eq!(left(), 0, "{ended}");
    }
    assert_eq!(asked(), before);
    word.store(0, AtomicOrdering::Relaxed);
    assert_eq!(left(), 1, "in the phase");
    assert_eq!(asked(), before + 1);
    word.store(ADVICE_FAR, AtomicOrdering::Relaxed);
    r.far_again();
    assert_eq!(r.shared.near().len(), 0, "put back");
    let before = asked();
    word.store(ADVICE_FILL, AtomicOrdering::Relaxed);
    assert_eq!(left(), 1, "in a fill");
    assert_eq!(asked(), before, "the fill's advice");
    // The fill asks for every segment as it begins, a scan's among them,
    // which may have been listed in the fill's word.
    r.advise_fill(true);
    assert_eq!(asked() - before, r.segs().len() as u64, "a fill begun");
    // A stretch of commits that ends in a fill and a phase of scans leaves
    // what it had to the scans, which take it for theirs already.
    r.shared.near().clear();
    r.segs()[0].near.store(false, AtomicOrdering::Relaxed);
    word.store(ADVICE_FAR, AtomicOrdering::Relaxed);
    assert!(r.quiet_begins(&r.segs()[0]), "a stretch");
    word.store(ADVICE_FILL, AtomicOrdering::Relaxed);
    r.quiet_ends(&r.segs()[0]);
    assert_eq!(r.shared.near().len(), 1, "the scan's");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The segment a point read puts back is let go with the list's lock given
/// up: one whose last state went meanwhile ends there, its file unmapped
/// and closed, which no other reader waits out.
#[test]
fn a_segment_put_back_is_let_go_outside_the_lists_lock() {
    let dir = crate::scratch::path("far-one");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, advised_by_hand()).unwrap();
    db.append(b"key", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    r.shared.advice.store(0, AtomicOrdering::Relaxed);
    r.scan_enters(0);
    // And one that has ended already.
    r.shared.near().insert(0, std::sync::Weak::new());
    r.shared.advice.store(ADVICE_FAR, AtomicOrdering::Relaxed);
    let s = r.far_one().expect("one listed").expect("and standing");
    assert!(r.shared.near.try_lock().is_ok(), "held with the segment");
    assert!(std::sync::Arc::ptr_eq(&s, &r.segs()[0]));
    assert!(r.far_one().expect("the other").is_none(), "ended");
    assert!(r.far_one().is_none(), "and no more");
    drop((s, r));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A promotion's segment takes over the form file of the one it replaces,
/// and with it what a stretch of commits is owed: the list names it, and it
/// is put back, where the segment it replaced has gone.
#[test]
fn a_quiet_stretchs_advice_goes_on_to_the_segment_that_replaces_one() {
    let dir = crate::scratch::path("quiet-heir");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        publish_in_background: false,
        ..advised_by_hand()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.append(b"key", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.with_maint(|m| {
        let open = |m: &Maint, name: &str| {
            let checks = &m.shared.store_checks;
            Seg::open(
                Home::at(&m.dir),
                name,
                true,
                true,
                true,
                KeyCheck::Never,
                checks,
            )
            .map(std::sync::Arc::new)
        };
        let old = open(m, &m.segs()[0].name)?;
        let new = open(m, &old.name)?;
        assert!(m.quiet_begins(&old), "premise: left the kernel's advice");
        list_seg(&mut m.quiet, &old);
        m.advice_follows(&old, &new, false);
        assert!(!old.near.load(AtomicOrdering::Relaxed));
        assert!(new.near.load(AtomicOrdering::Relaxed), "handed on");
        drop(old);
        m.quiet_look();
        assert!(m.quiet.is_empty() && !new.near.load(AtomicOrdering::Relaxed));
        Ok(())
    })
    .unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long scan walked with rests, as one under a cipher is, answers an
/// error at a page of counted keys that hands over nothing, as the other
/// walks taken a page at a time do (`tests/db.rs`,
/// `a_page_of_counted_keys_with_no_value_is_an_error_and_not_a_loop`):
/// it began the same page again until its count was the limit.
#[cfg(feature = "cipher")]
#[test]
fn a_rested_scan_ends_at_a_page_that_hands_nothing() {
    let dir = crate::scratch::path("rested-bare");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        zpages: ZPages::Off,
        ..Options::default()
    };
    let key = |k: usize| format!("key-{k:05}").into_bytes();
    let keys = 2 * SCAN_REST + 100;
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    for k in 0..keys {
        db.append(&key(k), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "premise: one partition");
    let mut handed = 0;
    {
        let e = db.enter();
        assert_eq!(
            e.r.scan_rested(b"", keys, |_, _| handed += 1).unwrap(),
            keys,
            "a partition as this engine writes it, page after page"
        );
    }
    assert_eq!(handed, keys);
    db.close().unwrap();
    for f in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name.starts_with("par-") && name.ends_with(".sup") {
            let mut w = SegmentWriter::create(f.path(), &SegmentOptions::default()).unwrap();
            for k in 0..keys {
                w.begin(&key(k)).unwrap();
                w.end().unwrap();
            }
            w.finish(1).unwrap();
        } else if name.starts_with("ord-") {
            std::fs::remove_file(f.path()).unwrap();
        }
    }
    let db = Db::open(&dir, opts).unwrap();
    assert_eq!(db.bare_walks(), (0, 0), "the slot says it holds none");
    let e = db.enter();
    let mut handed = 0;
    let said =
        e.r.scan_rested(b"", keys, |_, _| handed += 1)
            .expect_err("a page that hands nothing");
    assert!(said.to_string().contains("keys with no value"), "{said}");
    assert_eq!(handed, 0);
    drop(e);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The segment work does not sleep on advice a stretch of commits is owed
/// back (`Maint::quiet`): the steps after it put that back.
#[test]
fn advice_a_stretch_is_owed_keeps_the_segment_work_awake() {
    let dir = crate::scratch::path("owed");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        zpages: ZPages::Off,
        publish_in_background: false,
        ..advised_by_hand()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.append(b"key", b"value");
    db.commit().unwrap();
    db.with_maint(|m| {
        // Segments a stretch of commits left the kernel's advice are put
        // back by the steps after it, which a sleep would be before.
        assert!(m.idle_now(), "nothing owed");
        m.quiet.push(std::sync::Weak::new());
        assert!(!m.idle_now(), "advice owed");
        Ok(())
    })
    .unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
